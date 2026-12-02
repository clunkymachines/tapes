use std::{
    fs::{self, File},
    io::{BufRead, BufReader, BufWriter, Read},
    path::Path,
};

use hound::{SampleFormat, WavSpec, WavWriter};
use tempfile::NamedTempFile;

use crate::Result;

struct Block {
    frame: u64,
    frames: u64,
}

struct Track {
    name: &'static str,
    rate: u32,
    channels: u16,
    first_callback_ns: u64,
    blocks: Vec<Block>,
    invalid_tail: bool,
}

fn parse_row(line: &str) -> Option<(u64, u64, u32, u16, u64)> {
    let mut fields = line.split(',');
    Some((
        fields.next()?.parse().ok()?,
        fields.next()?.parse().ok()?,
        fields.next()?.parse().ok()?,
        fields.next()?.parse().ok()?,
        fields.next()?.parse().ok()?,
    ))
}

impl Track {
    fn open(raw: &Path, name: &'static str) -> Result<Self> {
        let file = File::open(raw.join(format!("{name}.csv")))?;
        let mut lines = BufReader::new(file).lines();
        let header = lines.next().transpose()?.ok_or("empty timing log")?;
        if !header.starts_with("frame_index,frames,sample_rate,channels,callback_elapsed_ns,") {
            return Err("unrecognized timing log".into());
        }
        let first = lines.next().transpose()?.ok_or("no recorded blocks")?;
        let (frame, frames, rate, channels, first_callback_ns) =
            parse_row(&first).ok_or("invalid first block")?;
        if !(1..=64).contains(&channels) || !(1..=768_000).contains(&rate) {
            return Err("unsupported recorded PCM format".into());
        }
        let mut blocks = vec![Block { frame, frames }];
        let mut end = frame.checked_add(frames).ok_or("invalid frame range")?;
        let mut invalid_tail = false;
        for line in lines {
            let line = line?;
            let Some((frame, frames, rate_next, channels_next, _)) = parse_row(&line) else {
                invalid_tail = true;
                break;
            };
            if frame < end || rate_next != rate || channels_next != channels {
                invalid_tail = true;
                break;
            }
            end = frame.checked_add(frames).ok_or("invalid frame range")?;
            blocks.push(Block { frame, frames });
        }
        Ok(Self {
            name,
            rate,
            channels,
            first_callback_ns,
            blocks,
            invalid_tail,
        })
    }

    fn write_wav(&self, path: &Path, origin_ns: u64, warnings: &mut Vec<String>) -> Result<u64> {
        let bytes_per_frame = u64::from(self.channels) * 4;
        let max_frames = (u64::from(u32::MAX) - 128) / bytes_per_frame;
        let pcm = File::open(path.join("raw").join(format!("{}.f32le", self.name)))?;
        let pcm_bytes = pcm.metadata()?.len();
        let mut available = pcm_bytes / bytes_per_frame;
        if available == 0 {
            return Err("no complete PCM frames".into());
        }
        let mut samples = BufReader::new(pcm);
        let mut temp = NamedTempFile::new_in(path)?;
        let mut wav = WavWriter::new(
            BufWriter::with_capacity(256 * 1024, temp.as_file_mut()),
            WavSpec {
                channels: self.channels,
                sample_rate: self.rate,
                bits_per_sample: 32,
                sample_format: SampleFormat::Float,
            },
        )?;
        let offset = (u128::from(self.first_callback_ns - origin_ns) * u128::from(self.rate)
            / 1_000_000_000) as u64;
        let mut total = 0;
        let mut missing = 0;
        let mut previous_end = self.blocks[0].frame;
        let mut buffer = vec![0_u8; 64 * 1024];
        write_silence(&mut wav, offset, self.channels, &mut total, max_frames)?;
        for block in &self.blocks {
            if available == 0 {
                break;
            }
            let gap = block.frame - previous_end;
            write_silence(&mut wav, gap, self.channels, &mut total, max_frames)?;
            missing += gap;
            let frames = block.frames.min(available);
            copy_samples(
                &mut samples,
                &mut wav,
                &mut buffer,
                frames,
                bytes_per_frame,
                &mut total,
                max_frames,
            )?;
            available -= frames;
            previous_end = block.frame + block.frames;
        }
        if available > 0 {
            copy_samples(
                &mut samples,
                &mut wav,
                &mut buffer,
                available,
                bytes_per_frame,
                &mut total,
                max_frames,
            )?;
            warnings.push(format!(
                "{}: saved {available} trailing frames with estimated timing",
                self.name
            ));
        }
        let indexed_frames: u64 = self.blocks.iter().map(|block| block.frames).sum();
        if self.invalid_tail
            || pcm_bytes % bytes_per_frame != 0
            || indexed_frames > pcm_bytes / bytes_per_frame
        {
            warnings.push(format!("{}: incomplete timing or PCM tail", self.name));
        }
        if self.blocks[0].frame > 0 || missing > 0 {
            warnings.push(format!(
                "{}: {} leading and {missing} inter-block frames lost",
                self.name, self.blocks[0].frame
            ));
        }
        wav.finalize()?;
        temp.as_file().sync_all()?;
        temp.persist(path.join(format!("{}.wav", self.name)))?;
        Ok(total * 1000 / u64::from(self.rate))
    }
}

fn check_length(total: &mut u64, frames: u64, limit: u64) -> Result<()> {
    *total = total
        .checked_add(frames)
        .filter(|length| *length <= limit)
        .ok_or("standard WAV size limit exceeded; raw tracks are preserved")?;
    Ok(())
}

fn write_silence<W: std::io::Write + std::io::Seek>(
    wav: &mut WavWriter<W>,
    frames: u64,
    channels: u16,
    total: &mut u64,
    limit: u64,
) -> Result<()> {
    check_length(total, frames, limit)?;
    for _ in 0..frames * u64::from(channels) {
        wav.write_sample(0.0_f32)?;
    }
    Ok(())
}

fn copy_samples<W: std::io::Write + std::io::Seek>(
    reader: &mut impl Read,
    wav: &mut WavWriter<W>,
    buffer: &mut [u8],
    frames: u64,
    frame_bytes: u64,
    total: &mut u64,
    limit: u64,
) -> Result<()> {
    check_length(total, frames, limit)?;
    let mut remaining = frames * frame_bytes;
    while remaining > 0 {
        let size = remaining.min(buffer.len() as u64) as usize;
        reader.read_exact(&mut buffer[..size])?;
        for sample in buffer[..size].as_chunks::<4>().0 {
            wav.write_sample(f32::from_le_bytes(*sample))?;
        }
        remaining -= size as u64;
    }
    Ok(())
}

pub struct Finalized {
    pub tracks: usize,
    pub duration_ms: u64,
    pub warnings: Vec<String>,
}

pub fn finalize(path: &Path, mic_only: bool) -> Finalized {
    let raw = path.join("raw");
    let mut warnings = Vec::new();
    let tracks: Vec<_> = (if mic_only {
        &(["microphone"])[..]
    } else {
        &(["microphone", "system"])[..]
    })
    .iter()
    .filter_map(|&name| match Track::open(&raw, name) {
        Ok(track) => Some(track),
        Err(error) => {
            warnings.push(format!("{name}: {error}"));
            None
        }
    })
    .collect();
    let origin = tracks
        .iter()
        .map(|track| track.first_callback_ns)
        .min()
        .unwrap_or(0);
    let mut finished = 0;
    let mut duration_ms = 0;
    for track in tracks {
        match track.write_wav(path, origin, &mut warnings) {
            Ok(duration) => {
                finished += 1;
                duration_ms = duration_ms.max(duration);
            }
            Err(error) => warnings.push(format!("{}: {error}", track.name)),
        }
    }
    Finalized {
        tracks: finished,
        duration_ms,
        warnings,
    }
}

pub fn has_wav(path: &Path, name: &str) -> bool {
    fs::symlink_metadata(path.join(format!("{name}.wav"))).is_ok_and(|metadata| metadata.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_pads_known_gaps_and_keeps_complete_tail_frames() {
        let session = tempfile::tempdir().unwrap();
        let raw = session.path().join("raw");
        fs::create_dir(&raw).unwrap();
        let csv = "frame_index,frames,sample_rate,channels,callback_elapsed_ns,graph_monotonic_ns\n1,2,16000,1,1,1\n5,2,16000,1,251000,251000\npartial";
        fs::write(raw.join("microphone.csv"), csv).unwrap();
        let mut pcm: Vec<_> = (1..=5)
            .flat_map(|value| (value as f32 / 8.0).to_le_bytes())
            .collect();
        pcm.push(0x7f);
        fs::write(raw.join("microphone.f32le"), &pcm).unwrap();

        let result = finalize(session.path(), true);

        let mut output = hound::WavReader::open(session.path().join("microphone.wav")).unwrap();
        let samples: Vec<_> = output
            .samples::<f32>()
            .map(|sample| sample.unwrap())
            .collect();
        assert_eq!(samples, [0.125, 0.25, 0.0, 0.0, 0.375, 0.5, 0.625]);
        assert_eq!(result.tracks, 1);
        assert!(
            result
                .warnings
                .iter()
                .any(|message| message.contains("trailing frames"))
        );
        assert_eq!(fs::read(raw.join("microphone.f32le")).unwrap(), pcm);
    }
}
