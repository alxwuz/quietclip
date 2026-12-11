//! RAM ring buffer of encoded video packets.
//!
//! One byte buffer allocated up front (sized from the max bitrate and clip length),
//! plus an index of packets. Eviction always removes whole GOPs (IDR to IDR), so the
//! oldest packet kept is always a keyframe and any clip can start decoding cleanly.

use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Entry {
    pub offset: usize,
    pub len: usize,
    /// 100 ns QPC units.
    pub pts: i64,
    pub key: bool,
}

pub struct VideoRing {
    buf: Vec<u8>,
    entries: VecDeque<Entry>,
    /// Next write position in `buf`.
    write: usize,
    /// Keep at least this much history (100 ns units).
    keep: i64,
    pub dropped_packets: u64,
}

/// A copy of the buffered clip, independent of the ring.
pub struct Snapshot {
    pub data: Vec<u8>,
    /// Offsets are into `data`.
    pub samples: Vec<Entry>,
}

impl VideoRing {
    /// `bytes`: buffer size; `keep_secs`: history to retain (clip length + IDR slack).
    pub fn new(bytes: usize, keep_secs: u32) -> Self {
        VideoRing {
            buf: vec![0u8; bytes.max(1)],
            entries: VecDeque::with_capacity(keep_secs as usize * 64),
            write: 0,
            keep: keep_secs as i64 * 10_000_000,
            dropped_packets: 0,
        }
    }

    /// Size for `secs` of video at `max_kbps`, plus 3 s of slack for the IDR before the
    /// window start and VBR peaks.
    pub fn bytes_for(max_kbps: u32, secs: u32) -> usize {
        max_kbps as usize * 1000 / 8 * (secs as usize + 3)
    }

    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.write = 0;
    }

    fn overlaps(e: &Entry, start: usize, len: usize) -> bool {
        e.offset < start + len && start < e.offset + e.len
    }

    /// Drop the oldest GOP (the front keyframe and everything up to the next keyframe).
    fn evict_gop(&mut self) {
        self.entries.pop_front();
        while self.entries.front().is_some_and(|e| !e.key) {
            self.entries.pop_front();
        }
    }

    pub fn push(&mut self, data: &[u8], pts: i64, key: bool) {
        let len = data.len();
        if len == 0 || len > self.buf.len() / 2 {
            self.dropped_packets += 1;
            return;
        }
        // The ring must start at a keyframe; drop leading non-key packets (stream start).
        if self.entries.is_empty() && !key {
            self.dropped_packets += 1;
            return;
        }
        if self.write + len > self.buf.len() {
            self.write = 0; // wrap; the unused tail is simply skipped
        }
        // Free the target region by evicting whole GOPs from the front.
        while self.entries.front().is_some_and(|e| Self::overlaps(e, self.write, len)) {
            self.evict_gop();
        }
        if self.entries.is_empty() && !key {
            // We just evicted everything, including the GOP this packet belongs to.
            self.dropped_packets += 1;
            return;
        }
        self.buf[self.write..self.write + len].copy_from_slice(data);
        self.entries.push_back(Entry { offset: self.write, len, pts, key });
        self.write += len;

        // Age-based eviction: drop the front GOP only while the *next* GOP still starts
        // at or before the oldest time we must keep, so the window stays fully covered.
        let oldest_needed = pts - self.keep;
        loop {
            let next_key = self.entries.iter().skip(1).find(|e| e.key).map(|e| e.pts);
            match next_key {
                Some(t) if t <= oldest_needed => self.evict_gop(),
                _ => break,
            }
        }
    }

    /// Copy the packets needed to show `[now - secs, now]`: starting at the latest
    /// keyframe at or before the window start (or the oldest keyframe we have).
    pub fn snapshot(&self, now: i64, secs: u32) -> Option<Snapshot> {
        let start = now - secs as i64 * 10_000_000;
        let first = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.key && e.pts <= start)
            .map(|(i, _)| i)
            .last()
            .unwrap_or(0);
        let picked: Vec<&Entry> = self.entries.iter().skip(first).collect();
        if picked.is_empty() {
            return None;
        }
        let total: usize = picked.iter().map(|e| e.len).sum();
        let mut data = Vec::with_capacity(total);
        let mut samples = Vec::with_capacity(picked.len());
        for e in picked {
            samples.push(Entry { offset: data.len(), len: e.len, pts: e.pts, key: e.key });
            data.extend_from_slice(&self.buf[e.offset..e.offset + e.len]);
        }
        Some(Snapshot { data, samples })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 10_000_000;

    /// 30 fps, keyframe every 2 s, each packet `size` bytes tagged with its index.
    fn feed(r: &mut VideoRing, from: usize, n: usize, size: usize) {
        for i in from..from + n {
            let pts = i as i64 * S / 30;
            let data = vec![(i % 251) as u8; size];
            r.push(&data, pts, i % 60 == 0);
        }
    }

    fn check_invariants(r: &VideoRing) {
        assert!(r.entries.front().map_or(true, |e| e.key), "ring must start at a keyframe");
        for w in r.entries.iter().collect::<Vec<_>>().windows(2) {
            assert!(w[0].pts < w[1].pts);
        }
    }

    #[test]
    fn keeps_window_and_starts_at_keyframe() {
        let mut r = VideoRing::new(10_000_000, 10 + 2);
        feed(&mut r, 0, 30 * 60, 1000); // 60 s
        check_invariants(&r);
        let oldest = r.entries.front().unwrap().pts;
        let newest = r.entries.back().unwrap().pts;
        // Covers at least 12 s, at most 12 s + one GOP.
        assert!(newest - oldest >= 12 * S - S / 30, "{}", (newest - oldest) as f64 / S as f64);
        assert!(newest - oldest <= 14 * S);
    }

    #[test]
    fn space_eviction_drops_whole_gops_and_wraps() {
        // Room for ~5 s at 10 kB/packet; ask to keep 60 s, so space decides.
        let mut r = VideoRing::new(30 * 5 * 10_000, 60);
        feed(&mut r, 0, 30 * 30, 10_000);
        check_invariants(&r);
        assert!(r.len() > 30 && r.len() <= 30 * 5);
        // Data integrity after wrapping: each packet still holds its own tag.
        let snap = r.snapshot(r.entries.back().unwrap().pts, 60).unwrap();
        for s in &snap.samples {
            let i = ((s.pts * 30 + S / 2) / S) as usize; // invert pts = i*S/30 (rounded)
            assert!(snap.data[s.offset..s.offset + s.len].iter().all(|&b| b == (i % 251) as u8));
        }
    }

    #[test]
    fn snapshot_starts_at_latest_keyframe_before_window() {
        let mut r = VideoRing::new(10_000_000, 30);
        feed(&mut r, 0, 30 * 20, 100); // 0..20 s, keys every 2 s
        let now = 20 * S;
        let snap = r.snapshot(now, 5).unwrap();
        // Window starts at 15 s; latest key at or before it is 14 s.
        assert!(snap.samples[0].key);
        assert_eq!(snap.samples[0].pts, 14 * S);
        assert_eq!(snap.samples.len(), 30 * 6);
    }

    #[test]
    fn drops_leading_non_keyframes_and_oversized_packets() {
        let mut r = VideoRing::new(1000, 10);
        r.push(&[1; 10], 0, false);
        assert_eq!(r.len(), 0);
        r.push(&[1; 600], 1, true); // > half the buffer
        assert_eq!(r.len(), 0);
        r.push(&[1; 10], 2, true);
        assert_eq!(r.len(), 1);
        assert_eq!(r.dropped_packets, 2);
    }
}
