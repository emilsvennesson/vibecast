//! Read pixels and PCM from the test player's actual DASH snapshot.
//! No microphone, sound device, network input or production media hooks.
use super::*;
use rustfft::{num_complex::Complex, FftPlanner};
use std::fs::File;
use std::io::Seek;
use std::process::Command;

#[derive(Default)]
pub(super) struct Frames {
    video: Option<(File, Vec<f64>, usize, usize)>,
    audio: Option<File>,
}

pub(super) fn install(page: &Page) -> Result<Option<Rc<RefCell<Frames>>>> {
    page.context.with(|ctx| {
        if !ctx.eval::<bool, _>("!!globalThis.__wptReadback")? {
            return Ok(None);
        }
        let data = Rc::new(RefCell::new(Frames::default()));
        let video = data.clone();
        ctx.globals().set(
            "__wptVideo",
            Function::new(ctx.clone(), move |time: f64, w: usize, h: usize| {
                video.borrow_mut().image(time, w, h)
            })?,
        )?;
        let audio = data.clone();
        ctx.globals().set(
            "__wptSpectrum",
            Function::new(ctx.clone(), move |time: f64, size: usize| {
                audio.borrow_mut().spectrum(time, size)
            })?,
        )?;
        Ok(Some(data))
    })
}

fn read(file: &mut File, options: &[&str]) -> Option<Vec<u8>> {
    file.rewind().ok()?;
    let output = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-nostdin",
            "-protocol_whitelist",
            "pipe",
            "-threads",
            "1",
            "-copyts",
            "-f",
            "mov",
            "-i",
            "pipe:0",
        ])
        .args(options)
        .arg("pipe:1")
        .stdin(file.try_clone().ok()?)
        .output()
        .ok()?;
    (output.status.success() && output.stderr.is_empty()).then_some(output.stdout)
}

impl Frames {
    pub fn track(&mut self, kind: &str, file: File, frames: &[Value], scale: f64) -> Option<()> {
        match kind {
            "video" => {
                let times = frames
                    .iter()
                    .map(|f| Some(f["pts"].as_f64()? / scale))
                    .collect::<Option<Vec<_>>>()?;
                let first = frames.first()?;
                self.video = Some((
                    file,
                    times,
                    first["width"].as_u64()? as usize,
                    first["height"].as_u64()? as usize,
                ));
            }
            "audio" => self.audio = Some(file),
            _ => return None,
        }
        Some(())
    }

    fn image(&mut self, time: f64, w: usize, h: usize) -> Option<String> {
        let (file, times, width, height) = self.video.as_mut()?;
        if (w, h) != (*width, *height) || w.checked_mul(h)? > 1920 * 1080 {
            return None;
        }
        let index = times.partition_point(|&pts| pts <= time).checked_sub(1)?;
        let rgba = read(
            file,
            &[
                "-vf",
                &format!("select=eq(n\\,{index})"),
                "-frames:v",
                "1",
                "-pix_fmt",
                "rgba",
                "-f",
                "rawvideo",
            ],
        )?;
        (rgba.len() == w * h * 4).then(|| STANDARD.encode(rgba))
    }

    fn spectrum(&mut self, time: f64, size: usize) -> Option<Vec<f32>> {
        if !(32..=32768).contains(&size) || !size.is_power_of_two() || !time.is_finite() {
            return None;
        }
        let end = (time * 48000.).round() as usize;
        let start = end.saturating_sub(size);
        let pcm = read(
            self.audio.as_mut()?,
            &[
                "-af",
                &format!("aresample=48000,atrim=start_pts={start}:end_pts={end}"),
                "-ac",
                "1",
                "-f",
                "f32le",
            ],
        )?;
        if pcm.len() != (end - start) * 4 {
            return None;
        }
        let mut samples = vec![Complex::default(); size];
        for (i, bytes) in pcm.chunks_exact(4).enumerate() {
            let n = i + size - (end - start);
            let phase = std::f32::consts::TAU * n as f32 / size as f32;
            let blackman = 0.42 - 0.5 * phase.cos() + 0.08 * (2. * phase).cos();
            samples[n].re = f32::from_le_bytes(bytes.try_into().ok()?) * blackman;
        }
        FftPlanner::new()
            .plan_fft_forward(size)
            .process(&mut samples);
        Some(
            samples[..size / 2]
                .iter()
                .map(|c| c.norm() / size as f32)
                .collect(),
        )
    }
}
