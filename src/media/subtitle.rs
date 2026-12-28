//! Reads the packets of subtitles, with `subtitle-tracer`.

use subtitle_tracer::{Decoder, Error, Format, Item};

use super::{Codec, Packet, Stream, Trouble, TroubleKind, guard};

/// A decoder for all subtitles but ASS, whose packets are events already.
pub struct SubtitleDecoder {
    format: Format,
    decoder: Decoder,
}

impl SubtitleDecoder {
    /// `size` is that of the video.
    pub fn new(stream: &Stream, size: Option<(u32, u32)>) -> Result<SubtitleDecoder, Trouble> {
        let Codec::Subtitle(format) = stream.codec else {
            let what = "there is no tracer for these subtitles";
            return Err(Trouble::new(TroubleKind::NoTracer, what));
        };
        let config = stream.config.as_deref().unwrap_or_default();
        SubtitleDecoder::with_format(format, config, size)
    }

    /// A decoder for the captions inside of a video. It takes all packets of
    /// the video.
    pub fn for_captions(video: &Stream) -> Option<SubtitleDecoder> {
        let size = video
            .video
            .as_ref()
            .map(|video| (video.width, video.height));
        // Without one, start codes are expected.
        let config = video.config.as_deref().filter(|_| !video.has_start_codes);
        let config = config.unwrap_or_default();
        SubtitleDecoder::with_format(video.captions?, config, size).ok()
    }

    pub fn with_format(
        format: Format,
        config: &[u8],
        size: Option<(u32, u32)>,
    ) -> Result<SubtitleDecoder, Trouble> {
        let mut decoder = guard(|| Decoder::new(format, config).map_err(trouble))?;
        if let Some((width, height)) = size {
            decoder.set_size(width, height);
        }
        Ok(SubtitleDecoder { format, decoder })
    }

    pub fn format(&self) -> Format {
        self.format
    }

    /// Takes a packet that starts at a time. Get what came out of it with
    /// [`SubtitleDecoder::next_item`], also after an error.
    pub fn decode(&mut self, packet: &Packet, time: i64) -> Result<(), Trouble> {
        self.decode_data(
            &packet.data,
            packet.addition.as_deref(),
            time,
            packet.duration,
        )
    }

    pub fn decode_data(
        &mut self,
        data: &[u8],
        addition: Option<&[u8]>,
        time: i64,
        duration: Option<i64>,
    ) -> Result<(), Trouble> {
        guard(|| {
            let result = self.decoder.push(data, addition, time, duration);
            result.map_err(trouble)
        })
    }

    pub fn next_item(&mut self) -> Option<Item> {
        self.decoder.next_item()
    }

    /// Gets the last captions out at the end.
    pub fn finish(&mut self) {
        // What a panic leaves behind is of no use any more.
        let _ = guard(|| {
            self.decoder.finish();
            Ok(())
        });
    }

    /// Forgets everything, for a jump.
    pub fn reset(&mut self) {
        self.decoder.reset();
    }
}

fn trouble(error: Error) -> Trouble {
    let kind = match error {
        Error::Unsupported(_) => TroubleKind::Unsupported,
        _ => TroubleKind::Damaged,
    };
    Trouble::new(kind, error)
}
