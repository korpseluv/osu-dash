use std::fs::{Metadata as FileMetadata, OpenOptions};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use lzma_rust2::LzmaReader;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// First `.osr` header version used by lazer.
pub const FIRST_LAZER_VERSION: i32 = 30_000_000;
/// First `.osr` version with a trailing compressed score-info field.
pub const FIRST_LAZER_SCORE_INFO_VERSION: i32 = 30_000_001;
pub const LEFT_BUTTONS: i32 = 1 | 4;
pub const RIGHT_BUTTONS: i32 = 2 | 8;

const MAX_REPLAY_BYTES: u64 = 32 << 20;
const MAX_SCORE_INFO_BYTES: u64 = 1 << 20;
const MAX_FRAME_TEXT_BYTES: u64 = 64 << 20;
const MAX_FRAME_RECORD_BYTES: u64 = 512;
const MAX_FRAME_RECORDS: usize = 1_000_000;
const MAX_LZMA_DICTIONARY_BYTES: u32 = 16 << 20;
const MAX_LZMA_MEMORY_KIB: u32 = 20 * 1024;
const DOT_NET_UNIX_EPOCH: i64 = 621_355_968_000_000_000;
const LAST_DOT_NET_TICK: i64 = 3_155_378_975_999_999_999;
const RNG_SEED_SENTINEL: i64 = -12_345;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub struct Metadata {
    pub digest: String,
    pub name: String,
    #[serde(rename = "BeatmapMD5")]
    pub beatmap_md5: String,
    pub player: String,
    #[serde(rename = "ReplayMD5")]
    pub replay_md5: String,
    pub played_at: String,
    #[serde(rename = "ScoreID")]
    pub score_id: i64,
    pub score_info: Option<Value>,
    pub ruleset: u8,
    pub version: i32,
    pub count300: u16,
    pub count100: u16,
    pub count50: u16,
    pub count_geki: u16,
    pub count_katu: u16,
    pub count_miss: u16,
    pub score: u32,
    pub max_combo: u16,
    pub full_combo: bool,
    pub mods: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Analysis {
    pub metadata: Metadata,
    pub inputs: InputSummary,
    pub hit_timing_unavailable_reason: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<Frame>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct InputSummary {
    pub frame_count: usize,
    pub first_frame_ms: i64,
    pub last_frame_ms: i64,
    pub cursor_travel_playfield_units: f64,
    pub left_presses: usize,
    pub right_presses: usize,
    pub left_releases: usize,
    pub right_releases: usize,
    pub mean_press_interval_ms: Option<f64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Frame {
    pub time_ms: i64,
    pub x: f64,
    pub y: f64,
    pub buttons: i32,
}

pub fn read_metadata(path: &Path) -> Result<Metadata> {
    let (name, data) = load_replay(path)?;
    let (metadata, _) = decode_metadata(name, &data)?;
    Ok(metadata)
}

pub fn analyze(path: &Path, include_frames: bool) -> Result<Analysis> {
    let (name, data) = load_replay(path)?;
    let (metadata, compressed_frames) = decode_metadata(name, &data)?;
    ensure!(
        metadata.ruleset == 0,
        "input analysis currently supports osu!standard replays"
    );
    let reader =
        lzma_reader(compressed_frames, MAX_FRAME_TEXT_BYTES).context("open replay frames")?;
    let (inputs, frames) = analyze_frames(reader, include_frames)?;
    Ok(Analysis {
        metadata,
        inputs,
        hit_timing_unavailable_reason:
            "Hit offsets and unstable rate require the exact beatmap and reconstructed object judgements."
                .to_owned(),
        frames,
    })
}

pub fn pressed(previous: i32, current: i32, mask: i32) -> bool {
    previous & mask == 0 && current & mask != 0
}

fn released(previous: i32, current: i32, mask: i32) -> bool {
    pressed(current, previous, mask)
}

fn load_replay(path: &Path) -> Result<(String, Vec<u8>)> {
    let initial = path.metadata().context("inspect replay file")?;
    ensure!(initial.is_file(), "replay must be a regular file");
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A path that becomes a FIFO after the metadata check must not block opening it.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).context("open replay file")?;
    let before = file.metadata()?;
    ensure!(
        before.is_file() && unchanged(&initial, &before)?,
        "export was replaced while opening"
    );
    ensure!(
        before.len() <= MAX_REPLAY_BYTES,
        "export exceeds the replay size limit"
    );

    let mut bounded = file.take(MAX_REPLAY_BYTES + 1);
    let mut data = Vec::new();
    bounded.read_to_end(&mut data).context("read export")?;
    let after = bounded.get_ref().metadata()?;
    ensure!(
        data.len() as u64 == before.len()
            && unchanged(&before, &after)?
            && unchanged(&before, &path.metadata()?)?,
        "export changed while being read"
    );
    let name = path.file_name().context("replay has no file name")?;
    Ok((name.to_string_lossy().into_owned(), data))
}

fn unchanged(left: &FileMetadata, right: &FileMetadata) -> Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if left.ino() != right.ino() || left.dev() != right.dev() {
            return Ok(false);
        }
    }

    Ok(left.len() == right.len() && left.modified()? == right.modified()?)
}

fn decode_metadata(name: String, data: &[u8]) -> Result<(Metadata, &[u8])> {
    let mut input = ReplayReader(data);
    let ruleset = input.u8()?;
    let version = input.i32()?;
    ensure!(ruleset <= 3 && version > 0, "invalid replay header");

    let beatmap_md5 = input.string()?;
    let player = input.string()?;
    let replay_md5 = input.string()?;
    let count300 = input.u16()?;
    let count100 = input.u16()?;
    let count50 = input.u16()?;
    let count_geki = input.u16()?;
    let count_katu = input.u16()?;
    let count_miss = input.u16()?;
    let score = input.u32()?;
    let max_combo = input.u16()?;
    let full_combo = input.u8()? != 0;
    let mods = input.u32()?;
    let _life_graph = input.string_bytes()?;
    let played_at = replay_timestamp(input.i64()?)?;
    let frame_size = input.i32()?;
    ensure!(frame_size > 0, "export has no replay frames");
    let compressed_frames = input.take(frame_size as usize)?;
    let mut score_id = match version {
        20_140_721.. => input.i64()?,
        20_121_008.. => input.i32()?.into(),
        _ => 0,
    };
    let score_info = if version >= FIRST_LAZER_SCORE_INFO_VERSION {
        let size = input.i32()?;
        ensure!(size >= 0, "invalid lazer score metadata size");
        let compressed = input.take(size as usize)?;
        // The lazer integer in the legacy score ID slot may be zero or unrelated.
        score_id = 0;
        if compressed.is_empty() {
            None
        } else {
            let info = read_score_info(compressed)?;
            score_id = info["online_id"].as_i64().unwrap_or_default();
            if let Some(online_id) = info.get("online_id") {
                ensure!(
                    online_id.is_null() || online_id.is_i64(),
                    "invalid lazer online score ID"
                );
            }
            Some(info)
        }
    } else {
        None
    };

    let metadata = Metadata {
        digest: format!("{:x}", Sha256::digest(data)),
        name,
        beatmap_md5,
        player,
        replay_md5,
        played_at,
        score_id,
        score_info,
        ruleset,
        version,
        count300,
        count100,
        count50,
        count_geki,
        count_katu,
        count_miss,
        score,
        max_combo,
        full_combo,
        mods,
    };
    Ok((metadata, compressed_frames))
}

fn replay_timestamp(ticks: i64) -> Result<String> {
    ensure!(
        (1..=LAST_DOT_NET_TICK).contains(&ticks),
        "invalid replay timestamp"
    );
    let unix_nanos = i128::from(ticks - DOT_NET_UNIX_EPOCH) * 100;
    Ok(OffsetDateTime::from_unix_timestamp_nanos(unix_nanos)?.format(&Rfc3339)?)
}

fn lzma_reader(input: &[u8], max_output_bytes: u64) -> Result<LzmaReader<&[u8]>> {
    let header = input.get(..13).context("truncated LZMA header")?;
    let dictionary = u32::from_le_bytes(header[1..5].try_into()?);
    ensure!(
        dictionary <= MAX_LZMA_DICTIONARY_BYTES,
        "LZMA dictionary exceeds the size limit"
    );
    let output_bytes = u64::from_le_bytes(header[5..].try_into()?);
    ensure!(
        output_bytes == u64::MAX || output_bytes <= max_output_bytes,
        "declared LZMA output exceeds the size limit"
    );
    Ok(LzmaReader::new_mem_limit(input, MAX_LZMA_MEMORY_KIB, None)?)
}

fn read_score_info(compressed: &[u8]) -> Result<Value> {
    let reader = lzma_reader(compressed, MAX_SCORE_INFO_BYTES).context("open lazer score info")?;
    let mut info = Vec::new();
    reader
        .take(MAX_SCORE_INFO_BYTES + 1)
        .read_to_end(&mut info)
        .context("read lazer score info")?;
    ensure!(
        info.len() as u64 <= MAX_SCORE_INFO_BYTES,
        "lazer score info exceeds the size limit"
    );
    let score: Value = serde_json::from_slice(&info).context("decode lazer score info")?;
    ensure!(
        score.is_object() || score.is_null(),
        "invalid lazer score info"
    );
    Ok(score)
}

struct ReplayReader<'a>(&'a [u8]);

impl<'a> ReplayReader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let (part, remaining) = self.0.split_at_checked(len).context("truncated replay")?;
        self.0 = remaining;
        Ok(part)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into()?))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }

    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into()?))
    }

    fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into()?))
    }

    fn string(&mut self) -> Result<String> {
        Ok(String::from_utf8_lossy(self.string_bytes()?).into_owned())
    }

    fn string_bytes(&mut self) -> Result<&'a [u8]> {
        match self.u8()? {
            0 => Ok(&[]),
            11 => {
                let mut len = 0u64;
                for shift in (0..64).step_by(7) {
                    let byte = self.u8()?;
                    ensure!(shift < 63 || byte <= 1, "invalid replay string length");
                    len |= u64::from(byte & 0x7f) << shift;
                    if byte < 0x80 {
                        return self.take(usize::try_from(len)?);
                    }
                }
                bail!("invalid replay string length");
            }
            marker => bail!("invalid replay string marker {marker}"),
        }
    }
}

fn analyze_frames(reader: impl Read, include_frames: bool) -> Result<(InputSummary, Vec<Frame>)> {
    let mut input = BufReader::new(reader).take(MAX_FRAME_TEXT_BYTES + 1);
    let mut summary = InputSummary::default();
    let mut frames = Vec::new();
    let mut record = Vec::new();
    let mut previous: Option<Frame> = None;
    let mut timestamp = 0i64;
    let mut ordinal = 0usize;
    let mut records = 0usize;
    let mut first_press = None;
    let mut last_press = None;
    let mut press_timestamps = 0usize;

    loop {
        record.clear();
        // Keep even unterminated or malformed records from growing the allocation.
        let read = (&mut input)
            .take(MAX_FRAME_RECORD_BYTES + 1)
            .read_until(b',', &mut record)
            .context("read replay frame stream")?;
        if read == 0 {
            break;
        }
        ensure!(
            input.limit() > 0,
            "decompressed replay exceeds the size limit"
        );
        records += 1;
        ensure!(
            records <= MAX_FRAME_RECORDS,
            "replay exceeds the frame count limit"
        );
        ensure!(
            read as u64 <= MAX_FRAME_RECORD_BYTES,
            "replay frame exceeds the record size limit"
        );
        if record.last() == Some(&b',') {
            record.pop();
        }
        let mut frame =
            parse_frame(&record).with_context(|| format!("read replay frame {records}"))?;
        if frame.time_ms == RNG_SEED_SENTINEL {
            continue;
        }
        timestamp = timestamp
            .checked_add(frame.time_ms)
            .context("replay frame timestamp overflow")?;
        frame.time_ms = timestamp;
        ordinal += 1;
        if ordinal <= 2 && frame.x == 256.0 && frame.y == -500.0 && frame.buttons == 0 {
            continue;
        }

        if let Some(prior) = previous {
            if frame.time_ms < prior.time_ms {
                continue;
            }
            summary.cursor_travel_playfield_units += (frame.x - prior.x).hypot(frame.y - prior.y);
            let left = pressed(prior.buttons, frame.buttons, LEFT_BUTTONS);
            let right = pressed(prior.buttons, frame.buttons, RIGHT_BUTTONS);
            summary.left_presses += usize::from(left);
            summary.right_presses += usize::from(right);
            summary.left_releases +=
                usize::from(released(prior.buttons, frame.buttons, LEFT_BUTTONS));
            summary.right_releases +=
                usize::from(released(prior.buttons, frame.buttons, RIGHT_BUTTONS));
            if (left || right) && last_press != Some(frame.time_ms) {
                first_press.get_or_insert(frame.time_ms);
                last_press = Some(frame.time_ms);
                press_timestamps += 1;
            }
        } else {
            summary.first_frame_ms = frame.time_ms;
        }

        summary.frame_count += 1;
        previous = Some(frame);
        if include_frames {
            frames.push(frame);
        }
    }

    summary.last_frame_ms = previous
        .context("replay has no usable cursor frames")?
        .time_ms;
    if let (Some(first), Some(last)) = (first_press, last_press)
        && press_timestamps > 1
    {
        summary.mean_press_interval_ms =
            Some((last - first) as f64 / (press_timestamps - 1) as f64);
    }
    Ok((summary, frames))
}

fn parse_frame(data: &[u8]) -> Result<Frame> {
    let mut columns = std::str::from_utf8(data)?.splitn(4, '|');
    let (Some(delta), Some(x), Some(y), Some(buttons)) = (
        columns.next(),
        columns.next(),
        columns.next(),
        columns.next(),
    ) else {
        bail!("expected a delta, cursor coordinates, and buttons");
    };
    let time_ms = match delta.parse::<i32>() {
        Ok(delta) => i64::from(delta),
        Err(_) => {
            // Older lazer exports may write fractional single-precision deltas.
            let delta = f64::from(delta.parse::<f32>().context("invalid frame delta")?);
            ensure!(
                (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&delta),
                "invalid frame delta"
            );
            delta.round_ties_even() as i64
        }
    };
    if time_ms == RNG_SEED_SENTINEL {
        return Ok(Frame {
            time_ms,
            x: 0.0,
            y: 0.0,
            buttons: 0,
        });
    }
    let x = f64::from(x.parse::<f32>().context("invalid cursor x coordinate")?);
    let y = f64::from(y.parse::<f32>().context("invalid cursor y coordinate")?);
    ensure!(x.is_finite() && y.is_finite(), "invalid cursor coordinates");
    Ok(Frame {
        time_ms,
        x,
        y,
        buttons: buttons.parse::<i32>().context("invalid button state")?,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;

    // Minimal LZMA-alone members with fixed input and an end-of-stream marker.
    const FRAMES: &[u8] = &[
        93, 0, 0, 128, 0, 255, 255, 255, 255, 255, 255, 255, 255, 0, 24, 31, 31, 4, 88, 49, 119,
        129, 183, 159, 111, 12, 21, 127, 238, 26, 248, 218, 29, 93, 70, 102, 56, 64, 142, 44, 110,
        122, 178, 225, 153, 37, 205, 17, 188, 145, 52, 109, 78, 253, 247, 145, 178, 0,
    ];
    const SCORE_INFO: &[u8] = &[
        93, 0, 0, 128, 0, 255, 255, 255, 255, 255, 255, 255, 255, 0, 61, 136, 137, 231, 35, 246,
        108, 89, 244, 38, 11, 122, 82, 251, 164, 129, 113, 130, 188, 42, 148, 56, 60, 77, 57, 192,
        122, 234, 167, 64, 143, 135, 142, 136, 203, 66, 188, 216, 197, 71, 80, 95, 168, 23, 225,
        212, 207, 69, 233, 56, 66, 231, 241, 144, 63, 22, 151, 200, 9, 215, 57, 159, 141, 73, 197,
        255, 255, 246, 174, 19, 0,
    ];

    fn export(version: i32, frames: &[u8], score_info: &[u8]) -> Vec<u8> {
        let mut data = vec![0];
        data.extend(version.to_le_bytes());
        for string in ["testbeatmap", "testplayer", "testreplay"] {
            data.extend([11, string.len() as u8]);
            data.extend(string.as_bytes());
        }
        for judgement in [1u16, 0, 0, 0, 0, 0] {
            data.extend(judgement.to_le_bytes());
        }
        data.extend(300u32.to_le_bytes());
        data.extend(1u16.to_le_bytes());
        data.push(1);
        data.extend(0u32.to_le_bytes());
        data.push(0);
        data.extend((DOT_NET_UNIX_EPOCH + 1_234_567).to_le_bytes());
        data.extend((frames.len() as i32).to_le_bytes());
        data.extend(frames);
        match version {
            20_140_721.. => data.extend(456i64.to_le_bytes()),
            20_121_008.. => data.extend(456i32.to_le_bytes()),
            _ => {}
        }
        if version >= FIRST_LAZER_SCORE_INFO_VERSION {
            data.extend((score_info.len() as i32).to_le_bytes());
            data.extend(score_info);
        }
        data
    }

    #[test]
    fn headers_without_score_info_preserve_versioned_score_identity() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("stable.osr");
        for (version, score_id) in [
            (30_000_000, 456),
            (20_201_226, 456),
            (20_130_101, 456),
            (20_120_101, 0),
        ] {
            fs::write(&path, export(version, FRAMES, &[]))?;
            let report = analyze(&path, true)?;
            assert_eq!(report.metadata.score_id, score_id);
            assert!(report.metadata.score_info.is_none());
            assert_eq!(report.metadata.name, "stable.osr");
            assert_eq!(report.metadata.played_at, "1970-01-01T00:00:00.1234567Z");
            assert_eq!(report.inputs.frame_count, 3);
            assert_eq!(report.inputs.left_presses, 1);
            assert_eq!(report.inputs.left_releases, 1);
            assert_eq!(report.inputs.cursor_travel_playfield_units, 5.0);
            assert_eq!(
                report.frames[1],
                Frame {
                    time_ms: 10,
                    x: 3.0,
                    y: 4.0,
                    buttons: 5
                }
            );
        }
        Ok(())
    }

    #[test]
    fn lazer_uses_score_info_and_keeps_go_json_field_names() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("lazer.osr");
        fs::write(&path, export(30_000_019, FRAMES, SCORE_INFO))?;
        let metadata = read_metadata(&path)?;
        assert_eq!(metadata.score_id, 1234);
        assert_eq!(metadata.digest.len(), 64);
        let report = serde_json::to_value(analyze(&path, false)?)?;
        assert_eq!(report["metadata"]["ScoreInfo"]["rank"], "A");
        assert_eq!(report["metadata"]["ScoreID"], 1234);
        assert_eq!(report["metadata"]["Count300"], 1);
        assert_eq!(report["metadata"]["BeatmapMD5"], "testbeatmap");
        assert_eq!(report["metadata"]["ReplayMD5"], "testreplay");
        assert!(report.get("frames").is_none());
        Ok(())
    }

    #[test]
    fn metadata_ingest_skips_bad_frame_payload_but_rejects_bad_envelopes() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("incomplete.osr");
        fs::write(&path, export(20_201_226, &[0; 5], &[]))?;
        assert_eq!(read_metadata(&path)?.score_id, 456);
        assert!(analyze(&path, true).is_err());

        let data = export(30_000_019, FRAMES, SCORE_INFO);
        for end in 0..data.len() {
            assert!(decode_metadata("truncated.osr".to_owned(), &data[..end]).is_err());
        }
        let mut data = export(30_000_019, FRAMES, SCORE_INFO);
        data[6] = 0xff;
        assert!(decode_metadata("bad-string.osr".to_owned(), &data).is_err());
        let mut frame_payload = FRAMES.to_vec();
        frame_payload[4] = 0xff;
        assert!(lzma_reader(&frame_payload, MAX_FRAME_TEXT_BYTES).is_err());
        let mut frame_payload = FRAMES.to_vec();
        frame_payload[5..13].copy_from_slice(&(MAX_FRAME_TEXT_BYTES + 1).to_le_bytes());
        assert!(lzma_reader(&frame_payload, MAX_FRAME_TEXT_BYTES).is_err());
        Ok(())
    }

    #[test]
    fn frames_keep_action_transitions_and_fractional_deltas() -> Result<()> {
        let input = "0|256|-500|0,-100|256|-500|0,25|0|0|0,10|3|4|5,0|3|4|7,10|3|4|4,20|3|4|2,-12345|0|0|4294967295";
        let (summary, frames) = analyze_frames(input.as_bytes(), true)?;
        assert_eq!(frames.len(), 5);
        assert_eq!(summary.frame_count, 5);
        assert_eq!(summary.first_frame_ms, -75);
        assert_eq!(summary.last_frame_ms, -35);
        assert_eq!(summary.cursor_travel_playfield_units, 5.0);
        assert_eq!(summary.left_presses, 1);
        assert_eq!(summary.right_presses, 2);
        assert_eq!(summary.left_releases, 1);
        assert_eq!(summary.right_releases, 1);
        assert_eq!(summary.mean_press_interval_ms, Some(30.0));

        let (summary, _) = analyze_frames("0|0|0|0,10.5|0|0|1,11.5|1|0|0,".as_bytes(), false)?;
        assert_eq!(summary.last_frame_ms, 22);
        assert_eq!(summary.left_presses, 1);
        assert_eq!(summary.mean_press_interval_ms, None);
        Ok(())
    }

    #[test]
    fn frames_reject_invalid_values_and_large_records() {
        for input in ["0|NaN|0|0", "0|0|0|bad", "inf|0|0|0", "0|0|0"] {
            assert!(analyze_frames(input.as_bytes(), false).is_err());
        }
        assert!(analyze_frames(vec![b'0'; 513].as_slice(), false).is_err());
        let too_many = b"0|0|0|0,".repeat(MAX_FRAME_RECORDS + 1);
        assert_eq!(
            analyze_frames(too_many.as_slice(), false)
                .unwrap_err()
                .to_string(),
            "replay exceeds the frame count limit"
        );
        assert_eq!(
            json!(replay_timestamp(DOT_NET_UNIX_EPOCH).unwrap()),
            "1970-01-01T00:00:00Z"
        );
    }
}
