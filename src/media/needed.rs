//! Finds out which packets other pictures are built from.
//!
//! Between two key frames, most pictures need others, but hardly ever all that
//! come before them. With AV1, a handful out of hundreds is usual.

use super::{Codec, Stream};

/// For each packet of H.264 and HEVC, whether other pictures may be built from
/// its picture. With other codecs, that is usual for all.
pub(super) fn references(stream: &Stream, packets: &[&[u8]]) -> Vec<bool> {
    let some = match stream.codec {
        Codec::H264 => find_references(stream, packets, role_264),
        Codec::Hevc => find_references(stream, packets, role_265),
        _ => None,
    };
    some.unwrap_or_else(|| vec![true; packets.len()])
}

/// What a NAL unit with a part of a picture tells about that picture: its layer
/// and whether others of that layer may need it.
type Role = (u8, bool);

fn find_references(
    stream: &Stream,
    packets: &[&[u8]],
    role: impl Fn(&[u8]) -> Option<Role>,
) -> Option<Vec<bool>> {
    let config = stream.config.as_deref().unwrap_or_default();
    let length_size = match stream.codec {
        _ if stream.has_start_codes => None,
        Codec::H264 => Some(usize::from(config.get(4)? & 3) + 1),
        _ => Some(usize::from(config.get(21)? & 3) + 1),
    };
    let roles = packets.iter().map(|packet| match length_size {
        Some(size) => super::video::units(packet, size).find_map(&role),
        None => r265_tracer::split_annex_b(packet)
            .into_iter()
            .find_map(&role),
    });
    let roles: Vec<Option<Role>> = roles.collect();
    // Lower layers are needed for higher ones, whatever they say.
    let highest = roles.iter().flatten().map(|(layer, _)| *layer).max()?;
    let is_reference = |role: &Option<Role>| *role != Some((highest, false));
    Some(roles.iter().map(is_reference).collect())
}

fn role_264(unit: &[u8]) -> Option<Role> {
    let header = *unit.first()?;
    matches!(header & 31, 1..=5).then_some((0, header >> 5 & 3 != 0))
}

fn role_265(unit: &[u8]) -> Option<Role> {
    let kind = unit.first()? >> 1 & 63;
    let layer = unit.get(1)? & 7;
    // Even numbers below 16 are for those that others of the layer do not need.
    (kind < 32).then_some((layer, kind >= 16 || kind % 2 == 1))
}

/// Reads just enough of AV1 to follow the references between frames.
pub(super) mod av1 {
    use std::ops::Range;

    const SEQUENCE_HEADER: u8 = 1;
    const FRAME_HEADER: u8 = 3;
    const TILE_GROUP: u8 = 4;
    const FRAME: u8 = 6;
    const REDUNDANT_FRAME_HEADER: u8 = 7;
    const ALL: u8 = 0xff;

    /// The frames in the places for references.
    pub type Slots = [Option<usize>; 8];

    /// A frame, or the order to show one that was decoded before.
    pub struct Frame {
        pub packet: usize,
        /// Where its OBUs are in the packet.
        pub parts: Vec<Range<usize>>,
        /// The places it is built from, one bit for each, and what has to be there.
        pub needs: u8,
        pub slots: Slots,
        /// The places that it is stored in, one bit for each.
        pub refresh: u8,
        pub is_shown: bool,
        /// Whether it only shows a frame that was decoded before.
        pub is_shown_again: bool,
        is_key: bool,
    }

    impl Frame {
        /// The places with the frames it needs, and these frames.
        pub fn needed(&self) -> impl Iterator<Item = (usize, usize)> {
            let is_needed = |slot: &usize| self.needs >> slot & 1 == 1;
            let all = (0..8).filter(is_needed);
            all.filter_map(|slot| Some((slot, self.slots[slot]?)))
        }

        /// Puts the frame, which has this number, into its places.
        pub fn store(&self, number: usize, slots: &mut Slots) {
            for (slot, frame) in slots.iter_mut().enumerate() {
                if self.refresh >> slot & 1 == 1 {
                    *frame = Some(number);
                }
            }
        }
    }

    /// The frames in packets that start at a key frame. Gives up at anything
    /// unusual.
    pub fn frames(packets: &[&[u8]]) -> Option<Vec<Frame>> {
        let mut frames: Vec<Frame> = Vec::new();
        let mut sequence: Option<(&[u8], Sequence)> = None;
        let mut slots = [None; 8];
        for (index, packet) in packets.iter().enumerate() {
            let mut at = 0;
            while at < packet.len() {
                let obu = Obu::read(packet, at)?;
                at = obu.range.end;
                match obu.kind {
                    SEQUENCE_HEADER => {
                        if sequence
                            .as_ref()
                            .is_none_or(|(data, _)| *data != obu.payload)
                        {
                            sequence.is_none().then_some(())?;
                            sequence = Some((obu.payload, Sequence::read(obu.payload)?));
                        }
                    }
                    FRAME_HEADER | FRAME => {
                        let (_, sequence) = sequence.as_ref()?;
                        let header = Header::read(obu.payload, sequence, obu.layers)?;
                        let mut frame = Frame {
                            packet: index,
                            parts: vec![obu.range],
                            needs: header.needs,
                            slots,
                            refresh: header.refresh,
                            is_shown: header.is_shown,
                            is_shown_again: header.is_shown_again,
                            is_key: header.is_key,
                        };
                        let count = frame.needed().count() as u32;
                        (count == frame.needs.count_ones()).then_some(())?;
                        if frame.is_shown_again {
                            let (_, shown) = frame.needed().next()?;
                            // A key frame then takes all places.
                            frame.is_key = frames[shown].is_key;
                            frame.refresh = if frame.is_key { ALL } else { 0 };
                        }
                        frame.store(frames.len(), &mut slots);
                        frames.push(frame);
                    }
                    TILE_GROUP | REDUNDANT_FRAME_HEADER => {
                        let frame = frames.last_mut().filter(|frame| frame.packet == index)?;
                        frame.parts.push(obu.range);
                    }
                    _ => {}
                }
            }
        }
        Some(frames)
    }

    struct Obu<'a> {
        kind: u8,
        /// The temporal and the spatial layer.
        layers: (u8, u8),
        payload: &'a [u8],
        /// All of it in the packet.
        range: Range<usize>,
    }

    impl Obu<'_> {
        fn read(packet: &[u8], start: usize) -> Option<Obu<'_>> {
            let header = *packet.get(start)?;
            let mut at = start + 1;
            let mut layers = (0, 0);
            if header & 4 != 0 {
                let byte = *packet.get(at)?;
                layers = (byte >> 5, byte >> 3 & 3);
                at += 1;
            }
            let mut size = packet.len() - at.min(packet.len());
            if header & 2 != 0 {
                size = 0;
                for shift in (0..).step_by(7).take(5) {
                    let byte = *packet.get(at)?;
                    at += 1;
                    size |= usize::from(byte & 0x7f) << shift;
                    if byte & 0x80 == 0 {
                        break;
                    }
                }
            }
            let end = at.checked_add(size)?;
            // Layers of different sizes depend on each other in more ways.
            (layers.1 == 0).then_some(())?;
            Some(Obu {
                kind: header >> 3 & 15,
                layers,
                payload: packet.get(at..end)?,
                range: start..end,
            })
        }
    }

    struct Bits<'a> {
        data: &'a [u8],
        position: usize,
    }

    impl Bits<'_> {
        fn flag(&mut self) -> Option<bool> {
            Some(self.bits(1)? == 1)
        }

        fn bits(&mut self, count: u32) -> Option<u32> {
            let mut value = 0;
            for _ in 0..count {
                let byte = self.data.get(self.position / 8)?;
                value = value << 1 | u32::from(byte >> (7 - self.position % 8) & 1);
                self.position += 1;
            }
            Some(value)
        }
    }

    /// What the headers of frames depend on.
    #[derive(Default)]
    struct Sequence {
        /// How long the time in each shown frame is.
        time_bits: u32,
        /// How long the times are at which buffers get free, and which layers the
        /// operating points with such times have.
        removal: Option<(u32, Vec<u32>)>,
        /// How long frame numbers and their differences are.
        frame_numbers: Option<(u32, u32)>,
        /// Whether all frames use tools for screens, or else each frame tells.
        screen_tools: Option<bool>,
        whole_motion: Option<bool>,
        order_bits: u32,
    }

    impl Sequence {
        fn read(data: &[u8]) -> Option<Sequence> {
            let mut bits = Bits { data, position: 0 };
            let mut sequence = Sequence::default();
            bits.bits(4)?;
            // That of a single picture.
            (!bits.flag()?).then_some(())?;
            let mut delay_bits = None;
            if bits.flag()? {
                bits.bits(32)?;
                bits.bits(32)?;
                let is_even = bits.flag()?;
                if is_even {
                    let mut zeros = 0;
                    while !bits.flag()? {
                        zeros += 1;
                    }
                    bits.bits(zeros)?;
                }
                if bits.flag()? {
                    delay_bits = Some(bits.bits(5)? + 1);
                    bits.bits(32)?;
                    sequence.removal = Some((bits.bits(5)? + 1, Vec::new()));
                    let time_bits = bits.bits(5)? + 1;
                    sequence.time_bits = if is_even { 0 } else { time_bits };
                }
            }
            let has_delay = bits.flag()?;
            for _ in 0..=bits.bits(5)? {
                let layers = bits.bits(12)?;
                let level = bits.bits(5)?;
                if level > 7 {
                    bits.flag()?;
                }
                if let Some(delay_bits) = delay_bits
                    && bits.flag()?
                {
                    bits.bits(delay_bits)?;
                    bits.bits(delay_bits)?;
                    bits.flag()?;
                    sequence.removal.as_mut()?.1.push(layers);
                }
                if has_delay && bits.flag()? {
                    bits.bits(4)?;
                }
            }
            let size_bits = [bits.bits(4)? + 1, bits.bits(4)? + 1];
            bits.bits(size_bits[0])?;
            bits.bits(size_bits[1])?;
            if bits.flag()? {
                let difference = bits.bits(4)? + 2;
                sequence.frame_numbers = Some((difference + bits.bits(3)? + 1, difference));
            }
            // Tools that say nothing about which frames are needed.
            bits.bits(3 + 4)?;
            let has_order = bits.flag()?;
            if has_order {
                bits.bits(2)?;
            }
            let mut choice = || {
                let is_open = bits.flag()?;
                Some(if is_open { None } else { Some(bits.flag()?) })
            };
            sequence.screen_tools = choice()?;
            if sequence.screen_tools != Some(false) {
                sequence.whole_motion = choice()?;
            }
            if has_order {
                sequence.order_bits = bits.bits(3)? + 1;
            }
            Some(sequence)
        }
    }

    struct Header {
        is_key: bool,
        is_shown: bool,
        /// Whether it only shows a frame that was decoded before.
        is_shown_again: bool,
        /// The places with the frames that it needs, one bit for each.
        needs: u8,
        /// The places that it is stored in.
        refresh: u8,
    }

    impl Header {
        fn read(data: &[u8], sequence: &Sequence, layers: (u8, u8)) -> Option<Header> {
            const KEY: u32 = 0;
            const ONLY_INTRA: u32 = 2;
            const SWITCH: u32 = 3;
            let mut bits = Bits { data, position: 0 };
            if bits.flag()? {
                return Some(Header {
                    is_key: false,
                    is_shown: true,
                    is_shown_again: true,
                    needs: 1 << bits.bits(3)?,
                    refresh: 0,
                });
            }
            let kind = bits.bits(2)?;
            let is_shown = bits.flag()?;
            if is_shown {
                bits.bits(sequence.time_bits)?;
            } else {
                bits.flag()?;
            }
            let takes_all = kind == SWITCH || kind == KEY && is_shown;
            let is_resilient = takes_all || bits.flag()?;
            let is_intra = kind == KEY || kind == ONLY_INTRA;
            bits.flag()?;
            let has_screen_tools = match sequence.screen_tools {
                Some(choice) => choice,
                None => bits.flag()?,
            };
            if has_screen_tools && sequence.whole_motion.is_none() {
                bits.flag()?;
            }
            if let Some((length, _)) = sequence.frame_numbers {
                bits.bits(length)?;
            }
            if kind != SWITCH {
                bits.flag()?;
            }
            bits.bits(sequence.order_bits)?;
            if !is_intra && !is_resilient {
                // One of the references, which are all needed anyway.
                bits.bits(3)?;
            }
            if let Some((length, points)) = &sequence.removal
                && bits.flag()?
            {
                for point in points {
                    let is_in = point >> layers.0 & point >> (layers.1 + 8) & 1 == 1;
                    if *point == 0 || is_in {
                        bits.bits(*length)?;
                    }
                }
            }
            let refresh = if takes_all { ALL } else { bits.bits(8)? as u8 };
            if is_resilient && (!is_intra || refresh != ALL) {
                for _ in 0..8 {
                    bits.bits(sequence.order_bits)?;
                }
            }
            let mut needs = 0;
            if !is_intra {
                if sequence.order_bits > 0 && bits.flag()? {
                    // The places follow from the order of the frames in all of them.
                    needs = ALL;
                } else {
                    for _ in 0..7 {
                        needs |= 1 << bits.bits(3)?;
                        if let Some((_, difference)) = sequence.frame_numbers {
                            bits.bits(difference)?;
                        }
                    }
                }
            }
            Some(Header {
                is_key: kind == KEY,
                is_shown,
                is_shown_again: false,
                needs,
                refresh,
            })
        }
    }
}
