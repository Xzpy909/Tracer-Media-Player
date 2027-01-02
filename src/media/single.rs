//! Decodes single pictures from anywhere in a video, with as little work as
//! possible.

use std::borrow::Cow;
use std::ops::Range;

use super::needed::av1::{self, Frame, Slots};
use super::needed::references;
use super::{Codec, Packet, Picture, Source, Stream, VideoDecoder};

/// Without a key frame in so many packets, there is no way to decode.
const KEY_SEARCH: usize = 600;
/// From one key frame to the next, at most.
const MOST_BYTES: usize = 256 << 20;
/// Packets after the next key frame that may be shown before it, at most.
const MOST_LATE: usize = 32;
/// How many packets after its own it may take until a picture comes out.
const MOST_WAIT: usize = 40;
/// How long a picture is shown if nothing tells.
const USUAL_DURATION: i64 = 1_000_000_000 / 24;

/// Gets pictures of a stream one by one. What was decoded for one of them helps
/// with others that are close to it.
pub struct SinglePictures {
    stream: Stream,
    decoder: VideoDecoder,
    group: Option<Group>,
}

impl SinglePictures {
    pub fn new(stream: &Stream, decoder: VideoDecoder) -> SinglePictures {
        SinglePictures {
            stream: stream.clone(),
            decoder,
            group: None,
        }
    }

    /// Decodes the picture that is shown at a time, or one within `slack` of it
    /// that takes the least work.
    ///
    /// All pictures that come out on the way go to `give`, with the time during
    /// which they are shown. Before each packet, `goes_on` can end the work. It gets
    /// the time up to the next key frame, for which the same packets are of use.
    /// Returns whether the wanted picture came out.
    pub fn decode(
        &mut self,
        source: &mut Source,
        time: i64,
        slack: i64,
        goes_on: &mut dyn FnMut(&Range<i64>) -> bool,
        give: &mut dyn FnMut(Range<i64>, &Picture),
    ) -> bool {
        let is_same = |group: &Group| group.range.contains(&time);
        if !self.group.as_ref().is_some_and(is_same) {
            // The old packets go first, because they can be large.
            self.group = None;
            self.group = Group::read(source, &self.stream, time);
        }
        let Some(group) = &mut self.group else {
            return false;
        };
        let Some(plan) = group.plan(time, slack) else {
            return false;
        };
        let decoder = &mut self.decoder;
        if plan.is_restart {
            decoder.reset();
            group.forget();
        }
        let mut is_found = false;
        for step in &plan.steps {
            if !goes_on(&group.range) {
                return false;
            }
            is_found |= group.pass(decoder, step, plan.target, give);
        }
        if is_found {
            return true;
        }
        // These give all they have without being reset after that.
        if !matches!(self.stream.codec, Codec::Av1 | Codec::Vp8 | Codec::Vp9) {
            // The others may need to see what comes next.
            let after = group.next.max(plan.target + 1)..group.packets.len();
            for packet in after.take(MOST_WAIT) {
                if !goes_on(&group.range) {
                    return false;
                }
                let step = Step::all(packet);
                if group.pass(decoder, &step, plan.target, give) {
                    return true;
                }
            }
            group.is_spent = true;
        }
        decoder.flush();
        group.take(decoder, plan.target, give)
    }
}

/// A packet to decode.
struct Step {
    packet: usize,
    /// Which frames in it, by their numbers. Without that it is all of it.
    frames: Option<Vec<usize>>,
}

impl Step {
    fn all(packet: usize) -> Step {
        Step {
            packet,
            frames: None,
        }
    }
}

struct Plan {
    /// The packet with the picture.
    target: usize,
    /// Whether the decoder has to forget everything first.
    is_restart: bool,
    steps: Vec<Step>,
}

/// A key frame and all packets up to the next one, and how much of that is
/// decoded.
struct Group {
    packets: Vec<Packet>,
    range: Range<i64>,
    /// When each picture is shown, if it is.
    shown: Vec<Option<Range<i64>>>,
    /// The packets with pictures, by the time at which these are shown, if the
    /// file does not tell the time of each. Then pictures follow each other as
    /// they come out.
    order: Option<Vec<usize>>,
    /// Whether others need the picture.
    is_reference: Vec<bool>,
    /// The frames of AV1, which are known better than that.
    frames: Option<Vec<Frame>>,

    /// What the decoder has in its places for AV1 frames.
    slots: Slots,
    /// The frame of AV1 after the last decoded one.
    next_frame: usize,
    is_decoded: Vec<bool>,
    /// The packet after the last decoded one.
    next: usize,
    /// How many pictures came out.
    count_out: usize,
    /// The start of the last one of them.
    last_out: Option<i64>,
    /// Whether the decoder cannot go on from here.
    is_spent: bool,
}

impl Group {
    fn read(source: &mut Source, stream: &Stream, time: i64) -> Option<Group> {
        source.seek(time).ok()?;
        let mut packets: Vec<Packet> = Vec::new();
        let mut starts: Vec<i64> = Vec::new();
        let mut next_start = time;
        // The next key frame and its time.
        let mut end: Option<(usize, i64)> = None;
        let mut bytes = 0;
        let mut skipped = 0;
        let mut is_complete = false;
        loop {
            let Some(packet) = source.next_packet().ok()? else {
                is_complete = end.is_none();
                break;
            };
            if packet.stream != stream.index {
                continue;
            }
            if packets.is_empty() && !packet.is_key {
                skipped += 1;
                (skipped < KEY_SEARCH).then_some(())?;
                continue;
            }
            let start = packet.time.unwrap_or(next_start);
            let duration = packet.duration.filter(|&duration| duration > 0);
            next_start = start + duration.unwrap_or(USUAL_DURATION);
            if let Some((key, key_start)) = end {
                // Some pictures come after it, but are shown before it.
                if start >= key_start || packets.len() > key + MOST_LATE {
                    break;
                }
            } else if packet.is_key && !packets.is_empty() {
                if start <= time {
                    // The container did not know of this one.
                    packets.clear();
                    starts.clear();
                    bytes = 0;
                } else {
                    end = Some((packets.len(), start));
                }
            }
            bytes += packet.data.len();
            packets.push(packet);
            starts.push(start);
            if bytes > MOST_BYTES {
                break;
            }
        }
        if let Some((key, _)) = end
            && packets.len() == key + 1
        {
            packets.pop();
            starts.pop();
        }
        let first = *starts.first()?;
        let last = end.map_or(i64::MAX, |(_, start)| start);

        let is_shown = |&index: &usize| {
            let shown = &packets[index].shown;
            shown.start < shown.end && (first..last).contains(&starts[index])
        };
        let mut order: Vec<usize> = (0..packets.len()).filter(is_shown).collect();
        order.sort_by_key(|&index| starts[index]);
        let mut shown = vec![None; packets.len()];
        for (place, &index) in order.iter().enumerate() {
            let end = match order.get(place + 1) {
                Some(&next) => starts[next],
                // The last picture stays until the end.
                None if end.is_some() || is_complete => last,
                None => starts[index] + 1,
            };
            shown[index] = Some(starts[index]..end);
        }
        let data: Vec<&[u8]> = packets.iter().map(|packet| &packet.data[..]).collect();
        let is_av1 = stream.codec == Codec::Av1;
        let has_times = packets.iter().all(|packet| packet.time.is_some());
        Some(Group {
            range: first.min(time)..last,
            shown,
            // To count them, all have to come out.
            is_reference: match has_times {
                true => references(stream, &data),
                false => vec![true; packets.len()],
            },
            order: (!has_times).then_some(order),
            frames: (is_av1 && has_times).then(|| av1::frames(&data)).flatten(),
            slots: [None; 8],
            next_frame: 0,
            is_decoded: vec![false; packets.len()],
            next: 0,
            count_out: 0,
            last_out: None,
            is_spent: true,
            packets,
        })
    }

    /// Starts again at the key frame.
    fn forget(&mut self) {
        self.slots = [None; 8];
        self.next_frame = 0;
        self.is_decoded.fill(false);
        self.next = 0;
        self.count_out = 0;
        self.last_out = None;
        self.is_spent = false;
    }

    fn plan(&self, time: i64, slack: i64) -> Option<Plan> {
        let is_near = |shown: &Range<i64>| shown.start <= time + slack && shown.end > time - slack;
        let near = (0..self.packets.len()).filter_map(|packet| {
            let shown = self.shown[packet].as_ref().filter(|shown| is_near(shown))?;
            let distance = (shown.start - time).abs();
            Some((self.plan_for(packet)?, distance))
        });
        let easiest = near.min_by_key(|(plan, distance)| (plan.steps.len(), *distance));
        easiest.map(|(plan, _)| plan).or_else(|| {
            // Before the first picture, the player shows that one.
            (time < self.packets[0].time?).then(|| self.plan_for(0))?
        })
    }

    fn plan_for(&self, target: usize) -> Option<Plan> {
        let with = |is_restart, steps| Plan {
            target,
            is_restart,
            steps,
        };
        if let Some(frames) = &self.frames {
            let is_it = |frame: &Frame| frame.packet == target && frame.is_shown;
            let frame = frames.iter().rposition(is_it)?;
            let rest = (!self.is_spent)
                .then(|| find_steps(frames, frame, &self.slots, self.next_frame))
                .flatten();
            return match rest {
                Some(steps) => Some(with(false, steps)),
                None => Some(with(true, find_steps(frames, frame, &[None; 8], 0)?)),
            };
        }
        let is_ahead = self.shown[target].as_ref().map(|shown| shown.start) > self.last_out;
        let goes_on =
            !self.is_spent && is_ahead && (target >= self.next || self.is_decoded[target]);
        let first = if goes_on { self.next } else { 0 };
        let packets = first..(target + 1).max(first);
        let needed = packets.filter(|&packet| packet == target || self.is_reference[packet]);
        Some(with(!goes_on, needed.map(Step::all).collect()))
    }

    /// Decodes a packet. Returns whether the picture of the target came out.
    fn pass(
        &mut self,
        decoder: &mut VideoDecoder,
        step: &Step,
        target: usize,
        give: &mut dyn FnMut(Range<i64>, &Picture),
    ) -> bool {
        let packet = &self.packets[step.packet];
        let data = self.data(step);
        if !data.is_empty() {
            let result = decoder.decode(&data, step.packet as i64, packet.time);
            // What comes next may still work, but not what comes before.
            self.is_spent |= result.is_err();
        }
        self.is_decoded[step.packet] = true;
        self.next = self.next.max(step.packet + 1);
        if let (Some(frames), Some(numbers)) = (&self.frames, &step.frames) {
            for &number in numbers {
                frames[number].store(number, &mut self.slots);
                self.next_frame = self.next_frame.max(number + 1);
            }
        }
        self.take(decoder, target, give)
    }

    /// Hands on the pictures that are ready.
    fn take(
        &mut self,
        decoder: &mut VideoDecoder,
        target: usize,
        give: &mut dyn FnMut(Range<i64>, &Picture),
    ) -> bool {
        let mut is_found = false;
        while let Ok(Some(picture)) = decoder.next_picture() {
            let count = self.count_out;
            self.count_out += 1;
            let packet = match &self.order {
                Some(order) => order.get(count).copied(),
                None => picture.tag.and_then(|tag| usize::try_from(tag).ok()),
            };
            let Some(packet) = packet.filter(|&packet| packet < self.packets.len()) else {
                continue;
            };
            is_found |= packet == target;
            if let Some(shown) = &self.shown[packet] {
                self.last_out = self.last_out.max(Some(shown.start));
                give(shown.clone(), &picture);
            }
        }
        is_found
    }

    /// The packet without the frames that are not needed.
    fn data(&self, step: &Step) -> Cow<'_, [u8]> {
        let data = &self.packets[step.packet].data;
        let (Some(frames), Some(needed)) = (&self.frames, &step.frames) else {
            return Cow::Borrowed(data);
        };
        let own = frames.iter().enumerate();
        let own = own.filter(|(_, frame)| frame.packet == step.packet);
        let mut others = own.filter(|(number, _)| !needed.contains(number));
        let Some((_, first)) = others.next() else {
            return Cow::Borrowed(data);
        };
        let mut rest = Vec::with_capacity(data.len());
        let mut at = 0;
        for part in std::iter::once(first)
            .chain(others.map(|(_, frame)| frame))
            .flat_map(|frame| &frame.parts)
        {
            rest.extend_from_slice(&data[at..part.start]);
            at = part.end;
        }
        rest.extend_from_slice(&data[at..]);
        Cow::Owned(rest)
    }
}

/// The packets to decode for a frame of AV1, when the decoder already has some
/// frames in its places and was last busy with the one before `next`. There are
/// none if something is missing that was replaced since.
fn find_steps(frames: &[Frame], wanted: usize, slots: &Slots, next: usize) -> Option<Vec<Step>> {
    let mut is_needed = vec![false; wanted + 1];
    is_needed[wanted] = true;
    for number in (0..=wanted).rev() {
        if is_needed[number] {
            for (_, other) in frames[number].needed() {
                is_needed[other] |= !slots.contains(&Some(other));
            }
        }
    }
    let mut slots = *slots;
    let mut steps: Vec<Step> = Vec::new();
    for (number, frame) in frames.iter().enumerate().take(wanted + 1) {
        let is_ready = frame
            .needed()
            .all(|(slot, other)| slots[slot] == Some(other));
        if is_needed[number] {
            is_ready.then_some(())?;
        } else {
            // This costs nothing and gives one more picture.
            let is_free = frame.is_shown_again && frame.refresh == 0 && number >= next;
            if !is_free || !is_ready {
                continue;
            }
        }
        frame.store(number, &mut slots);
        match steps.last_mut().filter(|step| step.packet == frame.packet) {
            Some(step) => step.frames.get_or_insert_default().push(number),
            None => steps.push(Step {
                packet: frame.packet,
                frames: Some(vec![number]),
            }),
        }
    }
    Some(steps)
}
