//! The unfinished queue as it is kept on disk between runs.
//!
//! Every job that is queued, running or paused is written to `queue.json`
//! beside the settings, together with the ranges it was fetching and how many
//! bytes of each had landed. On the next launch the manager rebuilds those
//! jobs, the supervisor re-probes the link, and the workers carry on from the
//! last confirmed byte inside every range.
//!
//! Only unfinished jobs are kept here: completed, failed and cancelled ones
//! already live in the history. A job whose server no longer offers the same
//! number of bytes, or whose partial file has gone, is downloaded afresh.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::torrent::TorrentChoice;
use super::{RequestContext, SegmentPlan, VideoChoice};

const VERSION: u32 = 1;

fn one_stream() -> usize {
    1
}

/// The whole file: the format version and the jobs it holds.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct QueueFile {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub jobs: Vec<SavedJob>,
}

/// One unfinished job, with the byte map it had when it was written.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SavedJob {
    #[serde(default)]
    pub id: u64,
    pub url: String,
    pub file_name: String,
    pub folder: String,
    #[serde(default = "one_stream")]
    pub per_network: usize,
    /// The local address of each network the job was spread over.
    #[serde(default)]
    pub binds: Vec<Option<String>>,
    #[serde(default)]
    pub networks: Vec<String>,
    #[serde(default)]
    pub requested_name: Option<String>,
    #[serde(default)]
    pub is_video: bool,
    /// Paused by the user, so it comes back paused rather than running.
    #[serde(default)]
    pub paused: bool,
    /// The size the server gave, to check the file has not changed under us.
    #[serde(default)]
    pub total: u64,
    #[serde(default)]
    pub ranges: bool,
    #[serde(default)]
    pub segments: Vec<SavedSegment>,
    #[serde(default)]
    pub context: SavedContext,
}

/// One byte range and the bytes it already holds.
#[derive(Serialize, Deserialize, Clone, Copy, Debug)]
pub struct SavedSegment {
    pub start: u64,
    pub end: u64,
    #[serde(default)]
    pub done: u64,
    #[serde(default)]
    pub network: usize,
    #[serde(default)]
    pub unbounded: bool,
}

impl SavedSegment {
    pub fn from_plan(plan: &SegmentPlan) -> Self {
        Self {
            start: plan.start,
            end: plan.end,
            done: plan.done,
            network: plan.network,
            unbounded: plan.unbounded,
        }
    }

    /// Back to a plan, with the byte count held inside its range: a file edited
    /// by hand may claim more bytes than the range can hold, and a counter past
    /// the end would stop the worker before it writes anything at all.
    pub fn plan(&self, lanes: usize) -> SegmentPlan {
        let done = if self.unbounded {
            self.done
        } else {
            let length = self.end.saturating_sub(self.start).saturating_add(1);
            self.done.min(length)
        };
        SegmentPlan {
            start: self.start,
            end: self.end,
            done,
            network: self.network.min(lanes.saturating_sub(1)),
            unbounded: self.unbounded,
        }
    }
}

/// The browser cookies, referer and agent the job's requests carry.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct SavedContext {
    #[serde(default)]
    pub cookies: Option<String>,
    #[serde(default)]
    pub referer: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
    /// The quality a video page was asked for, so a restart keeps it.
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub video: Option<VideoChoice>,
    #[serde(default)]
    pub torrent: Option<TorrentChoice>,
}

impl From<&RequestContext> for SavedContext {
    fn from(context: &RequestContext) -> Self {
        Self {
            cookies: context.cookies.clone(),
            referer: context.referer.clone(),
            user_agent: context.user_agent.clone(),
            format: context.format.clone(),
            video: context.video.clone(),
            torrent: context.torrent.clone(),
        }
    }
}

impl SavedContext {
    pub fn to_context(&self) -> RequestContext {
        RequestContext {
            cookies: self.cookies.clone(),
            referer: self.referer.clone(),
            user_agent: self.user_agent.clone(),
            format: self.format.clone(),
            video: self.video.clone(),
            torrent: self.torrent.clone(),
        }
    }
}

fn path() -> PathBuf {
    crate::store::config_dir().join("queue.json")
}

/// Reads the unfinished queue, or nothing when there is none to read.
pub fn load() -> Vec<SavedJob> {
    let Ok(text) = std::fs::read_to_string(path()) else {
        return Vec::new();
    };
    let Ok(file) = serde_json::from_str::<QueueFile>(&text) else {
        return Vec::new();
    };
    if file.version > VERSION {
        return Vec::new();
    }
    file.jobs
        .into_iter()
        .filter(|job| {
            (job.url.starts_with("http://") || job.url.starts_with("https://"))
                && !job.file_name.trim().is_empty()
                && !job.folder.trim().is_empty()
        })
        .collect()
}

/// Writes the unfinished queue in one piece, so a crash mid-write leaves the
/// previous copy intact instead of half a file.
pub fn save(jobs: Vec<SavedJob>) {
    let Ok(text) = serde_json::to_string_pretty(&QueueFile {
        version: VERSION,
        jobs,
    }) else {
        return;
    };
    let path = path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let temp = path.with_extension("json.tmp");
    if std::fs::write(&temp, text).is_err() {
        return;
    }
    if std::fs::rename(&temp, &path).is_err() {
        // Windows can refuse a replace when the target is held open.
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::rename(&temp, &path);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::engine::{Progress, Segment};

    fn job() -> SavedJob {
        SavedJob {
            id: 7,
            url: "https://example.test/big.iso".to_string(),
            file_name: "big.iso".to_string(),
            folder: "D:\\Downloads".to_string(),
            per_network: 4,
            binds: vec![Some("192.168.1.74".to_string()), None],
            networks: vec!["Ethernet".to_string(), "Default route".to_string()],
            requested_name: Some("big.iso".to_string()),
            is_video: false,
            paused: true,
            total: 9_000,
            ranges: true,
            segments: vec![
                SavedSegment {
                    start: 0,
                    end: 4_499,
                    done: 1_000,
                    network: 0,
                    unbounded: false,
                },
                SavedSegment {
                    start: 4_500,
                    end: 8_999,
                    done: 4_500,
                    network: 1,
                    unbounded: false,
                },
            ],
            context: SavedContext {
                cookies: Some("a=b".to_string()),
                referer: None,
                user_agent: None,
                format: None,
                video: None,
                torrent: None,
            },
        }
    }

    #[test]
    fn the_queue_round_trips_through_json() {
        let text = serde_json::to_string(&QueueFile {
            version: 1,
            jobs: vec![job()],
        })
        .expect("a queue");
        let back: QueueFile = serde_json::from_str(&text).expect("the same queue");
        let saved = &back.jobs[0];
        assert_eq!(saved.id, 7);
        assert_eq!(saved.url, "https://example.test/big.iso");
        assert_eq!(saved.file_name, "big.iso");
        assert_eq!(saved.folder, "D:\\Downloads");
        assert_eq!(saved.binds.len(), 2);
        assert_eq!(saved.binds[0].as_deref(), Some("192.168.1.74"));
        assert!(saved.paused);
        assert_eq!(saved.total, 9_000);
        assert_eq!(saved.segments.len(), 2);
        assert_eq!(saved.segments[1].done, 4_500);
        assert_eq!(saved.context.cookies.as_deref(), Some("a=b"));
    }

    #[test]
    fn a_queue_file_from_an_earlier_version_still_loads() {
        let text = r#"{
          "version": 1,
          "jobs": [
            {
              "id": 3,
              "url": "https://example.test/big.iso",
              "file_name": "big.iso",
              "folder": "D:\\Downloads",
              "per_network": 1,
              "binds": ["192.168.1.74", "10.0.0.5"],
              "networks": ["Ethernet", "Wi-Fi"],
              "requested_name": null,
              "is_video": false,
              "paused": false,
              "total": 9000,
              "ranges": true,
              "segments": [
                { "start": 0, "end": 4499, "done": 1000, "network": 0, "unbounded": false },
                { "start": 4500, "end": 8999, "done": 4500, "network": 1, "unbounded": false }
              ],
              "context": { "cookies": null, "referer": null, "user_agent": null, "format": null }
            }
          ]
        }"#;
        let file: QueueFile = serde_json::from_str(text).expect("a queue");
        let progress = Progress::new();
        *progress.segments.lock().expect("the ranges") = file.jobs[0]
            .segments
            .iter()
            .map(|saved| Arc::new(Segment::from_plan(&saved.plan(2))))
            .collect();
        let plan = |start, end, done, network| SegmentPlan {
            start,
            end,
            done,
            network,
            unbounded: false,
        };
        // Through the running job and back, so the next save writes the same ranges.
        assert_eq!(progress.plans(), [plan(0, 4499, 1000, 0), plan(4500, 8999, 4500, 1)]);
    }

    #[test]
    fn a_video_choice_comes_back_and_older_queues_still_load() {
        let choice = VideoChoice {
            height: None,
            audio: Some(crate::engine::AudioKind::Mp3),
            part: Some((130, 585)),
            subtitles: None,
        };
        let context = RequestContext { video: Some(choice.clone()), ..Default::default() };
        let text = serde_json::to_string(&SavedContext::from(&context)).unwrap();
        let back: SavedContext = serde_json::from_str(&text).unwrap();
        assert_eq!(back.to_context().video, Some(choice));

        let older: SavedContext = serde_json::from_str(r#"{"format":"best"}"#).unwrap();
        assert_eq!((older.format.as_deref(), older.video), (Some("best"), None));
    }

    #[test]
    fn a_segment_carries_no_more_than_its_own_range() {
        let over = SavedSegment {
            start: 100,
            end: 199,
            done: 5_000,
            network: 3,
            unbounded: false,
        };
        let plan = over.plan(2);
        assert_eq!(plan.done, 100);
        assert_eq!(plan.network, 1);
        // An open-ended range has no ceiling to clamp against.
        let open = SavedSegment {
            start: 0,
            end: u64::MAX - 1,
            done: 5_000,
            network: 0,
            unbounded: true,
        };
        assert_eq!(open.plan(1).done, 5_000);
    }

    #[test]
    fn a_job_without_a_file_or_folder_is_dropped() {
        let mut broken = job();
        broken.file_name = "  ".to_string();
        let text = serde_json::to_string(&QueueFile {
            version: 1,
            jobs: vec![broken],
        })
        .expect("a queue");
        let back: QueueFile = serde_json::from_str(&text).expect("the same queue");
        let kept: Vec<SavedJob> = back
            .jobs
            .into_iter()
            .filter(|job| {
                (job.url.starts_with("http://") || job.url.starts_with("https://"))
                    && !job.file_name.trim().is_empty()
                    && !job.folder.trim().is_empty()
            })
            .collect();
        assert!(kept.is_empty());
    }
}
