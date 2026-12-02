//! Whole-machine network throughput, read from the Windows interface table.
//!
//! Windows keeps a running byte count on every interface. Sampling those counts
//! and dividing by the time between samples gives the figure a network monitor
//! shows: every program's traffic on this PC, not only this app's downloads.
//!
//! The counters come from `GetIfTable2`, the current table: one row per
//! interface, with 64-bit octet counters in each direction. The older
//! `GetIfTable` reports the same adapter once per IP layer, which multiplies a
//! total by three on a machine with a VPN, and its counters are 32-bit.
//!
//! The table is reached with the same handful of Win32 declarations as the
//! taskbar and tray, so there is no crate and no background thread.

use std::time::Instant;

/// How often the counters are read. Twice a second is enough to look live and
/// keeps the sampling itself invisible.
const INTERVAL: f32 = 0.5;

/// The machine's traffic in bytes per second, each direction on its own.
pub(crate) struct NetStat {
    down: f64,
    up: f64,
    /// The last totals of each group, kept apart so the figures stay correct
    /// when traffic moves between a real adapter and a virtual one.
    last_hardware: Option<(u64, u64)>,
    last_other: Option<(u64, u64)>,
    sampled_at: Instant,
}

impl NetStat {
    pub(crate) fn new() -> Self {
        Self {
            down: 0.0,
            up: 0.0,
            last_hardware: None,
            last_other: None,
            sampled_at: Instant::now(),
        }
    }

    /// Bytes per second in and out across the machine. Cheap enough to call
    /// once a frame: the counters are only read every `INTERVAL` and the rest
    /// of the time the last figures are handed back.
    pub(crate) fn sample(&mut self) -> (f64, f64) {
        let elapsed = self.sampled_at.elapsed().as_secs_f64();
        if elapsed < INTERVAL as f64 {
            return (self.down, self.up);
        }
        self.sampled_at = Instant::now();
        let counters = octets();
        let hardware = growth(self.last_hardware, counters.hardware);
        let other = growth(self.last_other, counters.other);
        self.last_hardware = Some(counters.hardware);
        self.last_other = Some(counters.other);
        // A real adapter always carries its traffic in its own counters, so
        // while one is busy it is the whole figure: the virtual adapters
        // stacked on top of it would only repeat what already crossed it. When
        // no hardware adapter is busy the machine's traffic must be somewhere
        // else - a VPN tunnel, a bridged virtual switch - so those adapters
        // are counted instead. The choice is made on what each group moved
        // since the last sample, not on lifetime totals, which on a PC that
        // was on Ethernet at boot stay high long after it moved to a VPN.
        let (received, sent) = if hardware.0 + hardware.1 > 0 {
            hardware
        } else {
            other
        };
        let seconds = elapsed.max(0.05);
        self.down = received as f64 / seconds;
        self.up = sent as f64 / seconds;
        (self.down, self.up)
    }
}

/// Bytes added since the previous sample. A missing previous sample, or a
/// counter that went backwards because its adapter reset, counts as nothing
/// rather than as a spike.
fn growth(last: Option<(u64, u64)>, now: (u64, u64)) -> (u64, u64) {
    match last {
        Some((before_down, before_up)) => (
            now.0.saturating_sub(before_down),
            now.1.saturating_sub(before_up),
        ),
        None => (0, 0),
    }
}

/// One interface, as far as this app needs it.
struct Adapter {
    received: u64,
    sent: u64,
    /// A real piece of hardware, rather than a virtual adapter.
    hardware: bool,
    /// The link's MAC address. Windows repeats one physical link once per NDIS
    /// filter layer (WFP, QoS) and every repeat shares this address, which is
    /// how the repeats are folded together.
    link_address: [u8; 32],
    /// The address's length; zero when the adapter has none.
    link_address_len: u32,
    /// The adapter's own id, the identity of a row without an address.
    id: u64,
}

/// Counters for the two groups of adapters, kept separate because the choice
/// between them is made on how much each grew, not on how much it has carried.
struct Counters {
    hardware: (u64, u64),
    other: (u64, u64),
}

/// The interface's address and its length, the key that ties one link's
/// repeated rows together.
#[derive(Clone, Copy, PartialEq)]
enum Link {
    Address([u8; 32], u32),
    Id(u64),
}

fn link_of(adapter: &Adapter) -> Link {
    if adapter.link_address.iter().any(|byte| *byte != 0) {
        Link::Address(adapter.link_address, adapter.link_address_len)
    } else {
        Link::Id(adapter.id)
    }
}

/// Sum the counters of these adapters, counting each link once however many
/// filter layers report it. Repeats always hold the same counters; taking the
/// larger of them keeps a lagging layer from losing a few packets.
fn total<'a>(adapters: impl Iterator<Item = &'a Adapter>) -> (u64, u64) {
    let mut links: Vec<(Link, (u64, u64))> = Vec::new();
    for adapter in adapters {
        let counters = (adapter.received, adapter.sent);
        match links.iter_mut().find(|(link, _)| *link == link_of(adapter)) {
            Some((_, seen)) => {
                seen.0 = seen.0.max(counters.0);
                seen.1 = seen.1.max(counters.1);
            }
            None => links.push((link_of(adapter), counters)),
        }
    }
    links
        .into_iter()
        .fold((0, 0), |(received, sent), (_, counters)| {
            (received + counters.0, sent + counters.1)
        })
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::mem::size_of;

    /// `MIB_IF_ROW2`. Field order and the two gaps of padding are the SDK's;
    /// the size check below catches a mistake in either.
    #[repr(C)]
    struct MibIfRow2 {
        luid: u64,
        index: u32,
        guid: [u8; 16],
        alias: [u16; 257],
        description: [u16; 257],
        phys_len: u32,
        phys: [u8; 32],
        permanent_phys: [u8; 32],
        mtu: u32,
        kind: u32,
        tunnel: u32,
        media: u32,
        physical_medium: u32,
        access: u32,
        direction: u32,
        /// Eight one-bit flags, packed into the one byte.
        status_flags: u8,
        oper: u32,
        admin: u32,
        media_state: u32,
        network_guid: [u8; 16],
        connection: u32,
        transmit_speed: u64,
        receive_speed: u64,
        in_octets: u64,
        in_ucast_pkts: u64,
        in_nucast_pkts: u64,
        in_discards: u64,
        in_errors: u64,
        in_unknown: u64,
        in_ucast_octets: u64,
        in_multicast_octets: u64,
        in_broadcast_octets: u64,
        out_octets: u64,
        out_ucast_pkts: u64,
        out_nucast_pkts: u64,
        out_discards: u64,
        out_errors: u64,
        out_ucast_octets: u64,
        out_multicast_octets: u64,
        out_broadcast_octets: u64,
        out_qlen: u64,
    }

    /// Loopback and tunnel adapters replay traffic that already crossed a real
    /// one, so counting them would double a download.
    const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
    const IF_TYPE_TUNNEL: u32 = 131;

    /// The low bit of `InterfaceAndOperStatusFlags`: a real piece of hardware.
    /// Windows lists one physical link once per NDIS filter layer (WFP, QoS),
    /// and every layer repeats the identical counters, so summing them all
    /// multiplied this machine's traffic by four.
    const HARDWARE_INTERFACE: u8 = 0x01;

    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetIfTable2(table: *mut *mut u8) -> i32;
        fn FreeMibTable(memory: *mut c_void);
    }

    pub(super) fn adapters() -> Vec<super::Adapter> {
        debug_assert_eq!(size_of::<MibIfRow2>(), 1352);
        let mut table: *mut u8 = std::ptr::null_mut();
        let result = unsafe { GetIfTable2(&mut table) };
        if result != 0 || table.is_null() {
            return Vec::new();
        }
        let mut adapters = Vec::new();
        // SAFETY: the table is the buffer Windows allocated and the count heads
        // it; every row is inside that allocation and read unaligned.
        unsafe {
            let count = std::ptr::read_unaligned(table as *const u32) as usize;
            // `MIB_IF_TABLE2` pads the count to the row's eight-byte alignment.
            let first = table.add(8);
            for index in 0..count {
                let entry = std::ptr::read_unaligned(
                    first.add(index * size_of::<MibIfRow2>()) as *const MibIfRow2,
                );
                if entry.kind == IF_TYPE_SOFTWARE_LOOPBACK || entry.kind == IF_TYPE_TUNNEL {
                    continue;
                }
                adapters.push(super::Adapter {
                    received: entry.in_octets,
                    sent: entry.out_octets,
                    hardware: entry.status_flags & HARDWARE_INTERFACE != 0,
                    link_address: entry.phys,
                    link_address_len: entry.phys_len,
                    id: entry.luid,
                });
            }
            FreeMibTable(table as *mut c_void);
        }
        adapters
    }
}

fn octets() -> Counters {
    #[cfg(windows)]
    let adapters = win::adapters();
    #[cfg(not(windows))]
    let adapters: Vec<Adapter> = Vec::new();
    // The filter layers of a hardware adapter report the counters of that same
    // adapter, so they belong to the hardware figure alone and never to the
    // fallback, or every byte would be offered to both.
    let hardware_links: Vec<Link> = adapters
        .iter()
        .filter(|adapter| adapter.hardware)
        .map(link_of)
        .collect();
    Counters {
        hardware: total(adapters.iter().filter(|adapter| adapter.hardware)),
        other: total(adapters.iter().filter(|adapter| {
            !adapter.hardware && !hardware_links.contains(&link_of(adapter))
        })),
    }
}

#[cfg(all(test, windows))]
mod tests {
    fn adapter(id: u64, address: [u8; 6], hardware: bool, received: u64, sent: u64) -> super::Adapter {
        let mut link_address = [0u8; 32];
        link_address[..6].copy_from_slice(&address);
        super::Adapter {
            received,
            sent,
            hardware,
            link_address,
            link_address_len: 6,
            id,
        }
    }

    /// The row is read by hand, so a wrong field order would surface as
    /// nonsense; a machine with no counters at all means the parse failed.
    #[test]
    fn the_interface_table_is_read_without_falling_over() {
        let counters = super::octets();
        let (received, sent) = (
            counters.hardware.0 + counters.other.0,
            counters.hardware.1 + counters.other.1,
        );
        assert!(received > 0 || sent > 0, "no adapter counters at all");
    }

    /// One Ethernet link can arrive as the adapter plus a WFP, a QoS and a
    /// second WFP filter row, all holding the same totals. The four rows are
    /// one link's traffic, not four times it.
    #[test]
    fn the_filter_layers_of_one_link_are_counted_once() {
        let rows = [
            adapter(1, [0x00, 0xe0, 0x27, 0x29, 0xa1, 0x3c], false, 900, 100),
            adapter(2, [0x00, 0xe0, 0x27, 0x29, 0xa1, 0x3c], false, 900, 100),
            adapter(3, [0x00, 0xe0, 0x27, 0x29, 0xa1, 0x3c], false, 900, 100),
            adapter(4, [0x00, 0xe0, 0x27, 0x29, 0xa1, 0x3c], true, 900, 100),
        ];
        assert_eq!(super::total(rows.iter()), (900, 100));
    }

    /// Two adapters without an address are separate links: an adapter's own id
    /// keeps them apart where a shared "no address" key would merge them.
    #[test]
    fn addresses_absent_adapters_stay_separate() {
        let mut first = adapter(1, [0; 6], false, 300, 0);
        first.link_address_len = 0;
        let mut second = adapter(2, [0; 6], false, 200, 0);
        second.link_address_len = 0;
        let rows = [first, second];
        assert_eq!(super::total(rows.iter()), (500, 0));
    }
}
