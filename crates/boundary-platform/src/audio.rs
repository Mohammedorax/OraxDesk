//! WASAPI loopback captures only the desktop's default output device.
use anyhow::{Context, Result, bail, ensure};
use boundary_session::{Audio, AudioSender};
use cpal::{
    Device, FromSample, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::time::Instant;

pub(crate) fn start(tx: AudioSender) -> Result<Stream> {
    let device = cpal::default_host()
        .default_output_device()
        .context("No system playback device")?;
    let format = device.default_output_config()?;
    let config = format.config();
    ensure!(
        (1..=2).contains(&config.channels),
        "System audio requires a mono or stereo output device"
    );
    let stream = match format.sample_format() {
        cpal::SampleFormat::F32 => build::<f32>(&device, &config, tx)?,
        cpal::SampleFormat::I16 => build::<i16>(&device, &config, tx)?,
        cpal::SampleFormat::I32 => build::<i32>(&device, &config, tx)?,
        cpal::SampleFormat::U16 => build::<u16>(&device, &config, tx)?,
        _ => bail!("Unsupported system audio sample format"),
    };
    stream.play()?;
    Ok(stream)
}

fn build<T: SizedSample>(device: &Device, config: &StreamConfig, tx: AudioSender) -> Result<Stream>
where
    i16: FromSample<T>,
{
    let sample_rate = config.sample_rate.0;
    let channels = config.channels as u8;
    let started = Instant::now();
    let samples = Audio::MAX_SAMPLES;
    let mut pending = Vec::with_capacity(samples);
    // CPAL selects WASAPI loopback when an input stream is opened on an
    // output endpoint. No microphone is opened.
    Ok(device.build_input_stream(
        config,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            for sample in data {
                pending.push(i16::from_sample_(*sample));
                if pending.len() == samples {
                    let pcm = std::mem::replace(&mut pending, Vec::with_capacity(samples));
                    let _ = tx.try_send(Audio {
                        sample_rate,
                        channels,
                        pcm,
                        timestamp_ms: started.elapsed().as_millis() as u32,
                    });
                }
            }
        },
        |_| {},
        None,
    )?)
}
