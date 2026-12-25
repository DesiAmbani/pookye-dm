//! Which bytes a worker fetches next: a free range, or part of the slowest busy one.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use super::{Segment, SegmentPlan, CHUNK, STALLED_MS};

/// Less than this is not worth a new request, unless it takes `LONG` or more.
const WORTH_SHARING: u64 = 128 * 1024;
/// Seconds a small range may take before others help with it.
const LONG: u64 = 3;

pub(crate) enum Claim {
    /// A range nobody else works on; `busy` is set and is the worker's to clear.
    Work(Arc<Segment>),
    /// Nothing to take right now.
    Wait,
    /// Every byte has landed.
    Done,
}

/// The worker that asks for work.
pub(crate) struct Asker {
    pub network: usize,
    /// Its bytes per second lately; 0 while unknown.
    pub rate: u64,
    /// The site can answer from the middle of the file.
    pub ranges: bool,
    /// It may take bytes from a range another worker is on. Not after a failed request,
    /// unless bytes reached it before: then it was probably only a hiccup.
    pub may_split: bool,
}

/// Picks work for `asker`. The list stays in file order and always covers the same bytes.
pub(crate) fn claim(segments: &mut Vec<Arc<Segment>>, asker: &Asker, now_ms: u64) -> Claim {
    if segments.iter().all(|segment| segment.left() == 0) {
        return Claim::Done;
    }

    let free = |segment: &Arc<Segment>| {
        // Acquire pairs with the worker's release: its last bytes are counted by now.
        !segment.busy.load(Ordering::Acquire) && segment.left() > 0
    };
    let own = |segment: &Arc<Segment>| segment.network.load(Ordering::Relaxed) == asker.network;
    let found = segments
        .iter()
        .position(|segment| free(segment) && own(segment))
        .or_else(|| segments.iter().position(free));
    if let Some(index) = found {
        let segment = segments[index].clone();
        let done = segment.done.load(Ordering::Relaxed);
        if !own(&segment) && asker.ranges && done > 0 && !segment.unbounded {
            // The other network keeps the credit for the bytes it fetched.
            return Claim::Work(hand_over(segments, index, done, asker, segment.patience));
        }
        segment.network.store(asker.network, Ordering::Relaxed);
        segment.rate.store(asker.rate, Ordering::Relaxed);
        segment.busy.store(true, Ordering::Relaxed);
        return Claim::Work(segment);
    }

    if !asker.may_split {
        return Claim::Wait;
    }
    let stalled = |segment: &Segment| {
        let since = segment.waiting.load(Ordering::Relaxed);
        since != 0 && now_ms.saturating_sub(since) > segment.patience
    };
    let slowest = segments
        .iter()
        .enumerate()
        .filter(|(_, segment)| !segment.unbounded && segment.left() > 0)
        .filter_map(|(index, segment)| {
            if stalled(segment) {
                return Some((index, f64::INFINITY));
            }
            let left = segment.left();
            let rate = match segment.rate.load(Ordering::Relaxed) {
                0 => asker.rate,
                rate => rate,
            };
            let ends_soon = left < rate / 2;
            let trickles = rate > 0 && left / rate >= LONG;
            ((left >= WORTH_SHARING || trickles) && !ends_soon)
                .then(|| (index, left as f64 / rate.max(1) as f64))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1));
    let Some((index, time_left)) = slowest else {
        return Claim::Wait;
    };

    let segment = segments[index].clone();
    // The interface reads this list, so it must not wait here for a disk write.
    let Ok(mut edge) = segment.edge.try_lock() else {
        return Claim::Wait;
    };
    // Looked at again now that nobody can write: bytes may have landed since.
    let left = segment.left();
    let done = segment.done.load(Ordering::Relaxed);
    let (kept, patience) = if time_left.is_infinite() {
        // Its worker may be stuck for a while yet, and must not keep the file open.
        *edge = None;
        // The next worker waits longer before it loses the range in turn. Otherwise a
        // site that needs over 3 seconds to answer would see workers swap a range forever.
        (0, segment.patience * 2)
    } else {
        let rate = segment.rate.load(Ordering::Relaxed);
        let kept = if rate == 0 || asker.rate == 0 {
            left / 2
        } else {
            (left as u128 * rate as u128 / (rate as u128 + asker.rate as u128)) as u64
        };
        // A slow worker's share under one block saves nothing, and it could hold up the
        // end of the file with it.
        let share = left - kept;
        if share < CHUNK as u64 && share < kept {
            return Claim::Wait;
        }
        (kept, STALLED_MS)
    };
    if left == 0 {
        return Claim::Wait;
    }
    Claim::Work(hand_over(segments, index, done + kept, asker, patience))
}

/// Ends the range at `index` after `keep` bytes and gives the rest to `asker` as a new one.
fn hand_over(
    segments: &mut Vec<Arc<Segment>>,
    index: usize,
    keep: u64,
    asker: &Asker,
    patience: u64,
) -> Arc<Segment> {
    let old = &segments[index];
    let start = old.start + keep;
    let end = old.start + old.length() - 1;
    let mut rest = Segment::from_plan(&SegmentPlan {
        start,
        end,
        done: 0,
        network: asker.network,
        unbounded: false,
    });
    rest.patience = patience;
    rest.rate.store(asker.rate, Ordering::Relaxed);
    rest.busy.store(true, Ordering::Relaxed);
    let rest = Arc::new(rest);
    old.length.store(keep, Ordering::Relaxed);
    if keep == 0 {
        segments[index] = rest.clone();
    } else {
        segments.insert(index + 1, rest.clone());
    }
    rest
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::sync::atomic::Ordering::Relaxed;
    use std::sync::Arc;

    use super::{claim, Asker, Claim};
    use crate::engine::{Segment, SegmentPlan};

    fn segment(start: u64, length: u64, done: u64, network: usize) -> Arc<Segment> {
        Arc::new(Segment::from_plan(&SegmentPlan {
            start,
            end: start + length - 1,
            done,
            network,
            unbounded: false,
        }))
    }

    /// A range another worker is on, at this many bytes per second.
    fn busy(start: u64, length: u64, done: u64, rate: u64) -> Arc<Segment> {
        let segment = segment(start, length, done, 0);
        segment.busy.store(true, Relaxed);
        segment.rate.store(rate, Relaxed);
        segment
    }

    fn asker(network: usize, rate: u64) -> Asker {
        Asker {
            network,
            rate,
            ranges: true,
            may_split: true,
        }
    }

    fn work(claim: Claim) -> Arc<Segment> {
        match claim {
            Claim::Work(segment) => {
                assert!(segment.busy.load(Relaxed));
                segment
            }
            Claim::Wait => panic!("told to wait"),
            Claim::Done => panic!("told that all is done"),
        }
    }

    /// The list as `(start, length, done, network)`.
    fn listed(segments: &[Arc<Segment>]) -> Vec<(u64, u64, u64, usize)> {
        segments
            .iter()
            .map(|s| (s.start, s.length(), s.done.load(Relaxed), s.network.load(Relaxed)))
            .collect()
    }

    #[test]
    fn everything_done_ends_the_worker() {
        let mut segments = vec![segment(0, 100, 100, 0), busy(100, 50, 50, 0)];
        assert!(matches!(claim(&mut segments, &asker(0, 0), 0), Claim::Done));
    }

    #[test]
    fn a_free_range_goes_to_its_own_network_first() {
        let mut segments = vec![segment(0, 100, 0, 0), segment(100, 100, 30, 1)];
        assert_eq!(work(claim(&mut segments, &asker(1, 0), 0)).start, 100);
        // Its own is taken, so it helps out with the other one, which has no bytes to credit.
        assert_eq!(work(claim(&mut segments, &asker(1, 0), 0)).start, 0);
        assert_eq!(listed(&segments), [(0, 100, 0, 1), (100, 100, 30, 1)]);
        assert!(matches!(claim(&mut segments, &asker(1, 0), 0), Claim::Wait));
    }

    #[test]
    fn a_free_range_of_another_network_is_split_where_it_stands() {
        let mut segments = vec![segment(0, 1000, 400, 0)];
        assert_eq!(work(claim(&mut segments, &asker(1, 0), 0)).start, 400);
        assert_eq!(listed(&segments), [(0, 400, 400, 0), (400, 600, 0, 1)]);
    }

    #[test]
    fn without_range_support_a_free_range_stays_whole() {
        let mut segments = vec![segment(0, 1000, 400, 0)];
        let asker = Asker {
            ranges: false,
            may_split: false,
            ..asker(1, 0)
        };
        assert_eq!(work(claim(&mut segments, &asker, 0)).start, 0);
        assert_eq!(listed(&segments), [(0, 1000, 400, 1)]);
        assert!(matches!(claim(&mut segments, &asker, 0), Claim::Wait));
    }

    #[test]
    fn the_range_with_the_longest_wait_is_shared_by_speed() {
        let mut segments = vec![
            busy(0, 5_000_000, 0, 1_000_000),
            busy(5_000_000, 1_200_000, 100_000, 100_000),
        ];
        work(claim(&mut segments, &asker(1, 1_000_000), 0));
        assert_eq!(
            listed(&segments),
            [
                (0, 5_000_000, 0, 0),
                (5_000_000, 200_000, 100_000, 0),
                (5_200_000, 1_000_000, 0, 1),
            ]
        );
    }

    #[test]
    fn an_unknown_speed_means_half() {
        let mut segments = vec![busy(0, 1_000_000, 0, 0)];
        work(claim(&mut segments, &asker(1, 100_000), 0));
        assert_eq!(listed(&segments), [(0, 500_000, 0, 0), (500_000, 500_000, 0, 1)]);
    }

    #[test]
    fn a_range_about_to_end_is_left_alone() {
        let mut segments = vec![busy(0, 400_000, 0, 1_000_000)];
        assert!(matches!(claim(&mut segments, &asker(1, 1_000_000), 0), Claim::Wait));
        // Small, and done in 2 seconds.
        let mut segments = vec![busy(0, 100_000, 0, 50_000)];
        assert!(matches!(claim(&mut segments, &asker(1, 1_000_000), 0), Claim::Wait));
        // Small, and nobody knows how long it takes.
        let mut segments = vec![busy(0, 100_000, 0, 0)];
        assert!(matches!(claim(&mut segments, &asker(1, 0), 0), Claim::Wait));
    }

    #[test]
    fn a_small_range_at_a_trickle_is_shared() {
        for left in [100_000, 40_000] {
            let mut segments = vec![busy(0, left, 0, 1_000)];
            work(claim(&mut segments, &asker(1, 1_000_000), 0));
            assert!(segments[0].length() < 200);
        }
    }

    #[test]
    fn a_slow_worker_does_not_take_a_sliver() {
        // Its share would be 4 KB. Everybody would then wait for that at the end.
        let mut segments = vec![busy(0, 1_000_000, 0, 1_000_000)];
        assert!(matches!(claim(&mut segments, &asker(1, 4_000), 0), Claim::Wait));
        assert_eq!(listed(&segments), [(0, 1_000_000, 0, 0)]);
    }

    #[test]
    fn a_range_being_written_is_left_alone() {
        let mut segments = vec![busy(0, 1_000_000, 0, 1_000)];
        let held = segments[0].clone();
        let _edge = held.edge.lock().expect("the edge");
        assert!(matches!(claim(&mut segments, &asker(1, 1_000_000), 0), Claim::Wait));
    }

    #[test]
    fn a_stalled_range_is_taken_whole() {
        // Small and unmeasured: neither protects a range nobody is getting bytes for.
        let stuck = busy(0, 1000, 0, 0);
        stuck.waiting.store(5_000, Relaxed);
        let file = File::open(std::env::current_exe().expect("this program"));
        *stuck.edge.lock().expect("the edge") = file.ok();
        let mut segments = vec![stuck.clone()];
        let taken = work(claim(&mut segments, &asker(1, 0), 10_000));
        assert_eq!(listed(&segments), [(0, 1000, 0, 1)]);
        assert!(Arc::ptr_eq(&segments[0], &taken));
        // The stuck worker finds nothing left to write, and holds nothing open.
        assert_eq!(stuck.left(), 0);
        assert!(stuck.edge.lock().expect("the edge").is_none());

        // As silent as the first one, but the second worker gets more time.
        taken.waiting.store(10_000, Relaxed);
        assert!(matches!(claim(&mut segments, &asker(0, 0), 15_000), Claim::Wait));
        assert_eq!(work(claim(&mut segments, &asker(0, 0), 17_000)).start, 0);
    }

    #[test]
    fn a_failed_worker_only_takes_free_ranges() {
        let mut segments = vec![busy(0, 5_000_000, 0, 1_000), segment(5_000_000, 100, 0, 0)];
        let failed = Asker {
            may_split: false,
            ..asker(1, 1_000_000)
        };
        assert_eq!(work(claim(&mut segments, &failed, 0)).start, 5_000_000);
        assert!(matches!(claim(&mut segments, &failed, 0), Claim::Wait));
    }

    #[test]
    fn shared_ranges_always_tile_the_file() {
        const TOTAL: u64 = 1 << 40;
        let mut state = 7u64;
        let mut random = |below: u64| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            (state >> 33) % below
        };
        let mut segments = vec![segment(0, TOTAL, 0, 0)];
        let mut given = 0;
        for now in 0..10_000u64 {
            let asker = Asker {
                may_split: random(4) > 0,
                ..asker(random(3) as usize, random(50_000_000))
            };
            if let Claim::Work(segment) = claim(&mut segments, &asker, now * 1000) {
                given += 1;
                segment.rate.store(random(50_000_000), Relaxed);
            }
            // Some worker lands bytes, starts waiting, or stops.
            let one = &segments[random(segments.len() as u64) as usize];
            let landed = (one.left() as u128 * random(101) as u128 / 100) as u64;
            one.done.fetch_add(landed, Relaxed);
            one.waiting.store(random(2) * now * 1000, Relaxed);
            one.busy.store(random(3) > 0, Relaxed);

            let mut ranges = listed(&segments);
            ranges.sort_unstable();
            assert_eq!(ranges, listed(&segments), "the list is in file order");
            let mut next = 0;
            for (start, length, done, _) in ranges {
                assert_eq!(start, next);
                assert!(length > 0 && done <= length);
                next += length;
            }
            assert_eq!(next, TOTAL);
        }
        assert!(given > 500, "only {given} claims gave work");
    }
}
