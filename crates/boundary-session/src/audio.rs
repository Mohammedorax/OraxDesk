//! Short PCM blocks in unreliable QUIC datagrams. A slow link drops blocks
//! instead of delaying input or stacking seconds of audio.
const HEADER: usize = 9;
const MAX_SAMPLES: usize = 480;

#[derive(Debug)]
pub struct Audio {
    pub sample_rate: u32,
    pub channels: u8,
    pub timestamp_ms: u32,
    pub pcm: Vec<i16>,
}

impl Audio {
    pub const MAX_SAMPLES: usize = MAX_SAMPLES;

    pub(crate) fn encode(&self) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(HEADER + self.pcm.len() * 2);
        if !valid(self.sample_rate, self.channels, self.pcm.len()) {
            return None;
        }
        out.extend(self.sample_rate.to_le_bytes());
        out.push(self.channels);
        out.extend(self.timestamp_ms.to_le_bytes());
        for sample in &self.pcm {
            out.extend(sample.to_le_bytes());
        }
        Some(out)
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let (header, payload) = bytes.split_at_checked(HEADER)?;
        let sample_rate = u32::from_le_bytes(header[..4].try_into().ok()?);
        let channels = header[4];
        let timestamp_ms = u32::from_le_bytes(header[5..].try_into().ok()?);
        if payload.len() % 2 != 0 || !valid(sample_rate, channels, payload.len() / 2) {
            return None;
        }
        // The odd-length case was refused above, so the whole payload is a
        // sequence of complete 16-bit samples.
        let (samples, _rest) = payload.as_chunks::<2>();
        let pcm = samples
            .iter()
            .map(|sample| i16::from_le_bytes(*sample))
            .collect();
        Some(Self {
            sample_rate,
            channels,
            timestamp_ms,
            pcm,
        })
    }
}

fn valid(rate: u32, channels: u8, samples: usize) -> bool {
    (8_000..=192_000).contains(&rate)
        && (1..=2).contains(&channels)
        && samples > 0
        && samples <= MAX_SAMPLES
        && samples.is_multiple_of(usize::from(channels))
}

#[cfg(test)]
mod tests {
    use super::Audio;

    #[test]
    fn pcm_round_trips_and_refuses_bad_datagrams() {
        let block = Audio {
            sample_rate: 48_000,
            channels: 2,
            timestamp_ms: 12,
            pcm: vec![-17, 314],
        };
        let mut bytes = block.encode().unwrap();
        let decoded = Audio::decode(&bytes).unwrap();
        assert_eq!(decoded.pcm, block.pcm);
        assert_eq!(decoded.sample_rate, 48_000);
        assert_eq!(decoded.timestamp_ms, 12);
        bytes.pop();
        assert!(Audio::decode(&bytes).is_none());
        assert!(Audio::decode(&[0; 2048]).is_none());
    }
}
