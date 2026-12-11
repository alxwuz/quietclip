//! Minimal MP4 writer for HEVC: no re-encode, faststart (moov before mdat).
//!
//! Input is Annex-B access units from NVENC. Parameter sets (VPS/SPS/PPS) are moved
//! into the `hvcC` box and stripped from samples, as `hvc1` requires; every other NAL
//! is written length-prefixed (4 bytes).

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

const TIMESCALE: u32 = 90_000;
const NAL_VPS: u8 = 32;
const NAL_SPS: u8 = 33;
const NAL_PPS: u8 = 34;
const NAL_AUD: u8 = 35;

/// One access unit to write. `pts` is in 100 ns units.
pub struct Sample<'a> {
    pub data: &'a [u8],
    pub pts: i64,
    pub key: bool,
}

// ---- Annex-B ------------------------------------------------------------------------

/// Split an Annex-B buffer into NAL units (start codes removed).
pub fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &s) in starts.iter().enumerate() {
        let mut end = starts.get(k + 1).map_or(data.len(), |&n| n - 3);
        // A 4-byte start code leaves a trailing zero on the previous NAL.
        while end > s && data[end - 1] == 0 && k + 1 < starts.len() {
            end -= 1;
        }
        if end > s {
            out.push(&data[s..end]);
        }
    }
    out
}

pub fn nal_type(nal: &[u8]) -> u8 {
    (nal[0] >> 1) & 0x3f
}

// ---- SPS (just enough for hvcC) -------------------------------------------------------

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn u(&mut self, n: u32) -> Option<u64> {
        let mut v = 0u64;
        for _ in 0..n {
            let byte = *self.d.get(self.pos / 8)?;
            v = (v << 1) | ((byte >> (7 - self.pos % 8)) & 1) as u64;
            self.pos += 1;
        }
        Some(v)
    }

    fn ue(&mut self) -> Option<u64> {
        let mut zeros = 0;
        while self.u(1)? == 0 {
            zeros += 1;
            if zeros > 32 {
                return None;
            }
        }
        Some((1u64 << zeros) - 1 + self.u(zeros)?)
    }
}

/// Remove emulation-prevention bytes (00 00 03 -> 00 00).
fn rbsp(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

#[derive(Debug, PartialEq)]
pub struct SpsInfo {
    /// profile_space(2) tier(1) profile_idc(5), as one byte.
    pub profile_byte: u8,
    pub compat_flags: u32,
    pub constraint_flags: u64, // 48 bits
    pub level_idc: u8,
    pub chroma_format_idc: u8,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
    pub max_sub_layers: u8,
    pub temporal_id_nested: bool,
}

pub fn parse_sps(nal: &[u8]) -> Option<SpsInfo> {
    let r = rbsp(nal);
    let mut b = Bits { d: &r, pos: 16 }; // skip the 2-byte NAL header
    b.u(4)?; // sps_video_parameter_set_id
    let max_sub_layers_minus1 = b.u(3)? as u8;
    let temporal_id_nested = b.u(1)? == 1;
    // profile_tier_level(1, max_sub_layers_minus1)
    let profile_byte = b.u(8)? as u8;
    let compat_flags = b.u(32)? as u32;
    let constraint_flags = b.u(48)?;
    let level_idc = b.u(8)? as u8;
    let mut present = Vec::new();
    for _ in 0..max_sub_layers_minus1 {
        present.push((b.u(1)? == 1, b.u(1)? == 1));
    }
    if max_sub_layers_minus1 > 0 {
        for _ in max_sub_layers_minus1..8 {
            b.u(2)?;
        }
    }
    for (profile, level) in present {
        if profile {
            b.u(88)?;
        }
        if level {
            b.u(8)?;
        }
    }
    b.ue()?; // sps_seq_parameter_set_id
    let chroma_format_idc = b.ue()? as u8;
    if chroma_format_idc == 3 {
        b.u(1)?;
    }
    b.ue()?; // pic_width_in_luma_samples
    b.ue()?; // pic_height_in_luma_samples
    if b.u(1)? == 1 {
        for _ in 0..4 {
            b.ue()?; // conformance window offsets
        }
    }
    let bit_depth_luma_minus8 = b.ue()? as u8;
    let bit_depth_chroma_minus8 = b.ue()? as u8;
    Some(SpsInfo {
        profile_byte,
        compat_flags,
        constraint_flags,
        level_idc,
        chroma_format_idc,
        bit_depth_luma_minus8,
        bit_depth_chroma_minus8,
        max_sub_layers: max_sub_layers_minus1 + 1,
        temporal_id_nested,
    })
}

// ---- boxes ------------------------------------------------------------------------

fn be16(o: &mut Vec<u8>, v: u16) {
    o.extend_from_slice(&v.to_be_bytes());
}
fn be32(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&v.to_be_bytes());
}

fn bx(o: &mut Vec<u8>, kind: &[u8; 4], body: impl FnOnce(&mut Vec<u8>)) {
    let start = o.len();
    be32(o, 0);
    o.extend_from_slice(kind);
    body(o);
    let size = (o.len() - start) as u32;
    o[start..start + 4].copy_from_slice(&size.to_be_bytes());
}

fn full(o: &mut Vec<u8>, kind: &[u8; 4], version: u8, flags: u32, body: impl FnOnce(&mut Vec<u8>)) {
    bx(o, kind, |o| {
        be32(o, (version as u32) << 24 | (flags & 0xff_ffff));
        body(o);
    });
}

const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

fn hvcc(o: &mut Vec<u8>, sps: &SpsInfo, vps: &[u8], sps_nal: &[u8], pps: &[u8]) {
    bx(o, b"hvcC", |o| {
        o.push(1); // configurationVersion
        o.push(sps.profile_byte);
        be32(o, sps.compat_flags);
        o.extend_from_slice(&sps.constraint_flags.to_be_bytes()[2..]); // 48 bits
        o.push(sps.level_idc);
        be16(o, 0xf000); // reserved + min_spatial_segmentation_idc 0
        o.push(0xfc); // reserved + parallelismType 0
        o.push(0xfc | sps.chroma_format_idc);
        o.push(0xf8 | sps.bit_depth_luma_minus8);
        o.push(0xf8 | sps.bit_depth_chroma_minus8);
        be16(o, 0); // avgFrameRate unknown (VFR)
        // constantFrameRate 0, numTemporalLayers, temporalIdNested, lengthSizeMinusOne 3
        o.push((sps.max_sub_layers & 7) << 3 | (sps.temporal_id_nested as u8) << 2 | 3);
        o.push(3); // numOfArrays
        for (ty, nal) in [(NAL_VPS, vps), (NAL_SPS, sps_nal), (NAL_PPS, pps)] {
            o.push(0x80 | ty); // array_completeness 1
            be16(o, 1);
            be16(o, nal.len() as u16);
            o.extend_from_slice(nal);
        }
    });
}

/// An AAC track to add next to the video.
pub struct AudioTrack<'a> {
    pub name: &'a str,
    pub frames: &'a [Vec<u8>],
    pub channels: u16,
    pub bitrate: u32,
    /// Played by default. Exactly one audio track should be enabled.
    pub enabled: bool,
    /// Encoder delay to trim with an edit list, in 48 kHz frames.
    pub priming: u32,
}

const AUDIO_RATE: u32 = 48_000;
const AAC_FRAME: u32 = 1024;

enum Kind<'a> {
    Video { width: u32, height: u32, hvcc: &'a [u8] },
    Audio { channels: u16, bitrate: u32, asc: [u8; 2], priming: u32 },
}

struct Track<'a> {
    id: u32,
    kind: Kind<'a>,
    name: &'a str,
    enabled: bool,
    alternate_group: u16,
    timescale: u32,
    sizes: Vec<u32>,
    durations: Vec<u32>,
    /// 1-based sync sample numbers (video only; audio is all-sync).
    sync: Option<Vec<u32>>,
    /// Absolute file offset of each sample (filled once the mdat layout is known).
    offsets: Vec<u64>,
}

impl Track<'_> {
    fn media_duration(&self) -> u64 {
        self.durations.iter().map(|&d| d as u64).sum()
    }
    /// Presentation duration in ms (audio minus the trimmed priming).
    fn duration_ms(&self) -> u64 {
        let media = match self.kind {
            Kind::Audio { priming, .. } => self.media_duration().saturating_sub(priming as u64),
            _ => self.media_duration(),
        };
        media * 1000 / self.timescale as u64
    }
}

fn esds(o: &mut Vec<u8>, asc: &[u8; 2], bitrate: u32) {
    full(o, b"esds", 0, 0, |o| {
        // ES_Descriptor
        o.extend_from_slice(&[0x03, 3 + 15 + 4 + 3]);
        be16(o, 0); // ES_ID
        o.push(0); // flags
        // DecoderConfigDescriptor
        o.extend_from_slice(&[0x04, 13 + 4]);
        o.push(0x40); // objectTypeIndication: MPEG-4 AAC
        o.push(0x15); // streamType audio (5) << 2 | 1
        o.extend_from_slice(&[0, 0x18, 0]); // bufferSizeDB 6144
        be32(o, bitrate); // maxBitrate
        be32(o, bitrate); // avgBitrate
        // DecoderSpecificInfo: AudioSpecificConfig
        o.extend_from_slice(&[0x05, 2]);
        o.extend_from_slice(asc);
        // SLConfigDescriptor
        o.extend_from_slice(&[0x06, 1, 0x02]);
    });
}

fn trak(o: &mut Vec<u8>, t: &Track) {
    let is_video = matches!(t.kind, Kind::Video { .. });
    bx(o, b"trak", |o| {
        full(o, b"tkhd", 0, if t.enabled { 3 } else { 2 }, |o| {
            be32(o, 0);
            be32(o, 0);
            be32(o, t.id);
            be32(o, 0);
            be32(o, t.duration_ms() as u32);
            o.extend_from_slice(&[0; 8]);
            be16(o, 0); // layer
            be16(o, t.alternate_group);
            be16(o, if is_video { 0 } else { 0x0100 }); // volume
            be16(o, 0);
            MATRIX.iter().for_each(|&m| be32(o, m));
            let (w, h) = match t.kind {
                Kind::Video { width, height, .. } => (width, height),
                _ => (0, 0),
            };
            be32(o, w << 16);
            be32(o, h << 16);
        });
        if let Kind::Audio { priming, .. } = t.kind {
            // Edit list: start presentation after the encoder's priming frames.
            bx(o, b"edts", |o| {
                full(o, b"elst", 0, 0, |o| {
                    be32(o, 1);
                    be32(o, t.duration_ms() as u32); // segment_duration (movie timescale = ms)
                    be32(o, priming); // media_time (track timescale)
                    be32(o, 0x0001_0000); // media_rate 1.0
                });
            });
        }
        bx(o, b"mdia", |o| {
            full(o, b"mdhd", 0, 0, |o| {
                be32(o, 0);
                be32(o, 0);
                be32(o, t.timescale);
                be32(o, t.media_duration() as u32);
                be16(o, 0x55c4); // 'und'
                be16(o, 0);
            });
            full(o, b"hdlr", 0, 0, |o| {
                be32(o, 0);
                o.extend_from_slice(if is_video { b"vide" } else { b"soun" });
                o.extend_from_slice(&[0; 12]);
                o.extend_from_slice(t.name.as_bytes());
                o.push(0);
            });
            bx(o, b"minf", |o| {
                if is_video {
                    full(o, b"vmhd", 0, 1, |o| o.extend_from_slice(&[0; 8]));
                } else {
                    full(o, b"smhd", 0, 0, |o| o.extend_from_slice(&[0; 4]));
                }
                bx(o, b"dinf", |o| {
                    full(o, b"dref", 0, 0, |o| {
                        be32(o, 1);
                        full(o, b"url ", 0, 1, |_| {});
                    });
                });
                bx(o, b"stbl", |o| {
                    full(o, b"stsd", 0, 0, |o| {
                        be32(o, 1);
                        match &t.kind {
                            Kind::Video { width, height, hvcc } => bx(o, b"hvc1", |o| {
                                o.extend_from_slice(&[0; 6]);
                                be16(o, 1); // data_reference_index
                                o.extend_from_slice(&[0; 16]);
                                be16(o, *width as u16);
                                be16(o, *height as u16);
                                be32(o, 0x0048_0000); // 72 dpi
                                be32(o, 0x0048_0000);
                                be32(o, 0);
                                be16(o, 1); // frame_count
                                let mut name = [0u8; 32];
                                name[0] = 9;
                                name[1..10].copy_from_slice(b"QuietClip");
                                o.extend_from_slice(&name);
                                be16(o, 0x0018); // depth
                                be16(o, 0xffff); // pre_defined -1
                                o.extend_from_slice(hvcc);
                                // BT.709, limited range: matches the encoder's VUI.
                                bx(o, b"colr", |o| {
                                    o.extend_from_slice(b"nclx");
                                    be16(o, 1);
                                    be16(o, 1);
                                    be16(o, 1);
                                    o.push(0);
                                });
                            }),
                            Kind::Audio { channels, bitrate, asc, .. } => bx(o, b"mp4a", |o| {
                                o.extend_from_slice(&[0; 6]);
                                be16(o, 1); // data_reference_index
                                o.extend_from_slice(&[0; 8]);
                                be16(o, *channels);
                                be16(o, 16); // samplesize
                                be16(o, 0);
                                be16(o, 0);
                                be32(o, AUDIO_RATE << 16);
                                esds(o, asc, *bitrate);
                            }),
                        }
                    });
                    full(o, b"stts", 0, 0, |o| {
                        let mut runs: Vec<(u32, u32)> = Vec::new();
                        for &d in &t.durations {
                            match runs.last_mut() {
                                Some((n, dd)) if *dd == d => *n += 1,
                                _ => runs.push((1, d)),
                            }
                        }
                        be32(o, runs.len() as u32);
                        for (n, d) in runs {
                            be32(o, n);
                            be32(o, d);
                        }
                    });
                    if let Some(sync) = &t.sync {
                        full(o, b"stss", 0, 0, |o| {
                            be32(o, sync.len() as u32);
                            sync.iter().for_each(|&s| be32(o, s));
                        });
                    }
                    full(o, b"stsc", 0, 0, |o| {
                        be32(o, 1);
                        be32(o, 1); // first_chunk
                        be32(o, 1); // samples_per_chunk
                        be32(o, 1); // sample_description_index
                    });
                    full(o, b"stsz", 0, 0, |o| {
                        be32(o, 0);
                        be32(o, t.sizes.len() as u32);
                        t.sizes.iter().for_each(|&s| be32(o, s));
                    });
                    // One sample per chunk; offsets are absolute file positions.
                    full(o, b"stco", 0, 0, |o| {
                        be32(o, t.offsets.len() as u32);
                        t.offsets.iter().for_each(|&off| be32(o, off as u32));
                    });
                });
            });
        });
    });
}

fn moov(o: &mut Vec<u8>, tracks: &[Track]) {
    let dur_ms = tracks.first().map_or(0, |t| t.duration_ms()) as u32;
    bx(o, b"moov", |o| {
        full(o, b"mvhd", 0, 0, |o| {
            be32(o, 0);
            be32(o, 0);
            be32(o, 1000);
            be32(o, dur_ms);
            be32(o, 0x0001_0000); // rate 1.0
            be16(o, 0x0100); // volume 1.0
            o.extend_from_slice(&[0; 10]);
            MATRIX.iter().for_each(|&m| be32(o, m));
            o.extend_from_slice(&[0; 24]);
            be32(o, tracks.len() as u32 + 1); // next_track_ID
        });
        for t in tracks {
            trak(o, t);
        }
    });
}

/// Write video `samples` (first must be a keyframe carrying VPS/SPS/PPS) plus optional
/// AAC tracks to `path`. `last_duration` is in 100 ns units. Audio sample 0 is at video
/// time 0. Returns the clip duration in seconds.
pub fn write(
    path: &Path,
    samples: &[Sample],
    width: u32,
    height: u32,
    last_duration: i64,
    audio: &[AudioTrack],
) -> io::Result<f64> {
    let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
    let first = samples.first().ok_or_else(|| bad("no samples"))?;
    if !first.key {
        return Err(bad("clip must start at a keyframe"));
    }
    let nals0 = nal_units(first.data);
    let find = |ty| nals0.iter().copied().find(|n| !n.is_empty() && nal_type(n) == ty);
    let (vps, sps, pps) = match (find(NAL_VPS), find(NAL_SPS), find(NAL_PPS)) {
        (Some(v), Some(s), Some(p)) => (v, s, p),
        _ => return Err(bad("first keyframe has no VPS/SPS/PPS")),
    };
    let info = parse_sps(sps).ok_or_else(|| bad("unparsable SPS"))?;
    let mut hvcc_box = Vec::new();
    hvcc(&mut hvcc_box, &info, vps, sps, pps);

    // Video: NALs to keep per sample, sizes, sync table, 90 kHz durations.
    let keep = |n: &&[u8]| !n.is_empty() && !matches!(nal_type(n), NAL_VPS | NAL_SPS | NAL_PPS | NAL_AUD);
    let per_sample: Vec<Vec<&[u8]>> = samples.iter().map(|s| nal_units(s.data).into_iter().filter(keep).collect()).collect();
    let to90 = |t: i64| (t as i128 * TIMESCALE as i128 / 10_000_000) as i64;
    let mut video = Track {
        id: 1,
        kind: Kind::Video { width, height, hvcc: &hvcc_box },
        name: "QuietClip Video",
        enabled: true,
        alternate_group: 0,
        timescale: TIMESCALE,
        sizes: Vec::new(),
        durations: Vec::new(),
        sync: Some(Vec::new()),
        offsets: Vec::new(),
    };
    for (i, s) in samples.iter().enumerate() {
        video.sizes.push(per_sample[i].iter().map(|n| 4 + n.len() as u32).sum());
        if s.key {
            video.sync.as_mut().unwrap().push(i as u32 + 1);
        }
        let d = match samples.get(i + 1) {
            Some(next) => to90(next.pts) - to90(s.pts),
            None => to90(last_duration),
        };
        video.durations.push(d.clamp(1, u32::MAX as i64) as u32);
    }
    let mut tracks = vec![video];
    for (k, a) in audio.iter().enumerate() {
        tracks.push(Track {
            id: k as u32 + 2,
            kind: Kind::Audio {
                channels: a.channels,
                bitrate: a.bitrate,
                asc: crate::audio::audio_specific_config(a.channels),
                priming: a.priming,
            },
            name: a.name,
            enabled: a.enabled,
            alternate_group: 1, // audio tracks are alternatives; players pick the enabled one
            timescale: AUDIO_RATE,
            sizes: a.frames.iter().map(|f| f.len() as u32).collect(),
            durations: vec![AAC_FRAME; a.frames.len()],
            sync: None,
            offsets: Vec::new(),
        });
    }

    // Interleave samples by presentation time so streaming playback reads forward.
    let mut order: Vec<(f64, usize, usize)> = Vec::new();
    for (ti, t) in tracks.iter().enumerate() {
        let mut acc = 0u64;
        let shift = match t.kind {
            Kind::Audio { priming, .. } => priming as f64 / t.timescale as f64,
            _ => 0.0,
        };
        for (si, &d) in t.durations.iter().enumerate() {
            order.push((acc as f64 / t.timescale as f64 - shift, ti, si));
            acc += d as u64;
        }
    }
    order.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));

    let mut ftyp = Vec::new();
    bx(&mut ftyp, b"ftyp", |o| {
        o.extend_from_slice(b"isom");
        be32(o, 0x200);
        for b in [b"isom", b"iso2", b"hvc1", b"mp41"] {
            o.extend_from_slice(b);
        }
    });
    let payload: u64 = tracks.iter().flat_map(|t| t.sizes.iter()).map(|&s| s as u64).sum();
    if payload + 8 > u32::MAX as u64 {
        return Err(bad("clip larger than 4 GB"));
    }
    // moov's size doesn't depend on offset values: measure with placeholders, then fill.
    let assign_offsets = |tracks: &mut [Track], base: u64| {
        for t in tracks.iter_mut() {
            t.offsets = vec![0; t.sizes.len()];
        }
        let mut off = base;
        for &(_, ti, si) in &order {
            tracks[ti].offsets[si] = off;
            off += tracks[ti].sizes[si] as u64;
        }
    };
    assign_offsets(&mut tracks, 0);
    let mut probe = Vec::new();
    moov(&mut probe, &tracks);
    assign_offsets(&mut tracks, (ftyp.len() + probe.len() + 8) as u64);
    let mut moov_box = Vec::with_capacity(probe.len());
    moov(&mut moov_box, &tracks);
    debug_assert_eq!(probe.len(), moov_box.len());

    let tmp = path.with_extension("mp4.part");
    {
        let mut f = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
        f.write_all(&ftyp)?;
        f.write_all(&moov_box)?;
        f.write_all(&((payload + 8) as u32).to_be_bytes())?;
        f.write_all(b"mdat")?;
        for &(_, ti, si) in &order {
            if ti == 0 {
                for n in &per_sample[si] {
                    f.write_all(&(n.len() as u32).to_be_bytes())?;
                    f.write_all(n)?;
                }
            } else {
                f.write_all(&audio[ti - 1].frames[si])?;
            }
        }
        f.flush()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(tracks[0].media_duration() as f64 / TIMESCALE as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_annexb_with_3_and_4_byte_start_codes() {
        let d = [0, 0, 0, 1, 0x40, 1, 9, 0, 0, 1, 0x42, 1, 7, 0, 0, 0, 1, 0x26, 1, 5];
        let n = nal_units(&d);
        assert_eq!(n, vec![&[0x40, 1, 9][..], &[0x42, 1, 7][..], &[0x26, 1, 5][..]]);
        assert_eq!(nal_type(n[0]), NAL_VPS);
        assert_eq!(nal_type(n[1]), NAL_SPS);
        assert_eq!(nal_type(n[2]), 19); // IDR_W_RADL
    }

    #[test]
    fn removes_emulation_prevention() {
        assert_eq!(rbsp(&[0, 0, 3, 1, 0, 0, 3, 0]), vec![0, 0, 1, 0, 0, 0]);
    }

    #[test]
    fn exp_golomb() {
        // bits: 1 | 010 | 011 | 00100 -> 0, 1, 2, 3
        let d = [0b1010_0110, 0b0100_0000];
        let mut b = Bits { d: &d, pos: 0 };
        assert_eq!([b.ue(), b.ue(), b.ue(), b.ue()], [Some(0), Some(1), Some(2), Some(3)]);
    }

    const VPS: [u8; 24] = [
        0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x03, 0x00, 0x78, 0x97, 0x02, 0x40,
    ];
    const PPS: [u8; 7] = [0x44, 0x01, 0xc0, 0xf7, 0xc0, 0xcc, 0x90];

    fn annexb(nals: &[&[u8]]) -> Vec<u8> {
        nals.iter().flat_map(|n| [&[0u8, 0, 0, 1][..], n].concat()).collect()
    }

    fn boxes(d: &[u8]) -> Vec<([u8; 4], usize)> {
        let mut out = Vec::new();
        let mut i = 0;
        while i + 8 <= d.len() {
            let size = u32::from_be_bytes(d[i..i + 4].try_into().unwrap()) as usize;
            out.push((d[i + 4..i + 8].try_into().unwrap(), size));
            i += size.max(8);
        }
        out
    }

    #[test]
    fn writes_faststart_hvc1_file_with_param_sets_moved_to_hvcc() {
        let sps = sps_bytes();
        let idr = annexb(&[&VPS, &sps, &PPS, &[0x26, 0x01, 0xaa, 0xbb]]);
        let p = annexb(&[&[0x02, 0x01, 0xcc]]);
        let s = 10_000_000i64;
        let samples = [
            Sample { data: &idr, pts: 0, key: true },
            Sample { data: &p, pts: s / 30, key: false },
            Sample { data: &p, pts: s / 30 * 3, key: false }, // VFR gap
        ];
        let path = std::env::temp_dir().join(format!("qc_mp4_test_{}.mp4", std::process::id()));
        let dur = write(&path, &samples, 1920, 1080, s / 30, &[]).unwrap();
        let file = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        let top = boxes(&file);
        let kinds: Vec<&[u8; 4]> = top.iter().map(|(k, _)| k).collect();
        assert_eq!(kinds, vec![b"ftyp", b"moov", b"mdat"], "faststart order");
        assert_eq!(top.iter().map(|(_, n)| n).sum::<usize>(), file.len(), "box sizes cover the file");
        assert!((dur - 4.0 / 30.0).abs() < 0.001, "{dur}");
        // Samples are length-prefixed and parameter sets live only in hvcC.
        let mdat = &file[file.len() - top[2].1 + 8..];
        assert_eq!(mdat, [&[0, 0, 0, 4, 0x26, 0x01, 0xaa, 0xbb][..], &[0, 0, 0, 3, 0x02, 0x01, 0xcc], &[0, 0, 0, 3, 0x02, 0x01, 0xcc]].concat());
        let find = |pat: &[u8]| file.windows(pat.len()).position(|w| w == pat);
        assert!(find(b"hvcC").is_some() && find(&sps).is_some() && find(b"stss").is_some());
        // stco points at the first sample inside mdat.
        let stco = find(b"stco").unwrap();
        let first_off = u32::from_be_bytes(file[stco + 12..stco + 16].try_into().unwrap()) as usize;
        assert_eq!(&file[first_off..first_off + 8], &[0, 0, 0, 4, 0x26, 0x01, 0xaa, 0xbb]);
    }

    #[test]
    fn audio_tracks_are_interleaved_and_addressed_correctly() {
        let sps = sps_bytes();
        let idr = annexb(&[&VPS, &sps, &PPS, &[0x26, 0x01, 0xaa]]);
        let p = annexb(&[&[0x02, 0x01, 0xbb]]);
        let s = 10_000_000i64;
        // 1 s of video at 10 fps.
        let samples: Vec<Sample> =
            (0..10).map(|i| Sample { data: if i == 0 { &idr } else { &p }, pts: i * s / 10, key: i == 0 }).collect();
        // ~1 s of fake AAC frames, each tagged with its index; two tracks.
        let mk = |tag: u8| -> Vec<Vec<u8>> { (0..47u8).map(|i| vec![tag, i, 0xee]).collect() };
        let (mix, mic) = (mk(0xa1), mk(0xa2));
        let audio = [
            AudioTrack { name: "Mix", frames: &mix, channels: 2, bitrate: 160_000, enabled: true, priming: 1024 },
            AudioTrack { name: "Microphone", frames: &mic, channels: 1, bitrate: 96_000, enabled: false, priming: 1024 },
        ];
        let path = std::env::temp_dir().join(format!("qc_mp4_audio_{}.mp4", std::process::id()));
        write(&path, &samples, 1920, 1080, s / 10, &audio).unwrap();
        let file = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        let top = boxes(&file);
        assert_eq!(top.iter().map(|(_, n)| n).sum::<usize>(), file.len());
        let find_all = |pat: &[u8]| -> Vec<usize> {
            file.windows(pat.len()).enumerate().filter(|(_, w)| *w == pat).map(|(i, _)| i).collect()
        };
        assert_eq!(find_all(b"trak").len(), 3);
        assert_eq!(find_all(b"mp4a").len(), 2);
        assert_eq!(find_all(b"elst").len(), 2);
        // Every stco entry of every track points at that track's sample.
        let stcos = find_all(b"stco");
        assert_eq!(stcos.len(), 3);
        for (k, &pos) in stcos.iter().enumerate().skip(1) {
            let n = u32::from_be_bytes(file[pos + 8..pos + 12].try_into().unwrap()) as usize;
            assert_eq!(n, 47);
            for i in 0..n {
                let o = pos + 12 + i * 4;
                let off = u32::from_be_bytes(file[o..o + 4].try_into().unwrap()) as usize;
                assert_eq!(&file[off..off + 3], &[if k == 1 { 0xa1 } else { 0xa2 }, i as u8, 0xee]);
            }
        }
        // Interleaved: the first audio frame sits before the last video sample in mdat.
        let first_audio = find_all(&[0xa1, 0, 0xee])[0];
        let last_video = *find_all(&[0, 0, 0, 3, 0x02, 0x01, 0xbb]).last().unwrap();
        assert!(first_audio < last_video, "audio and video are interleaved");
    }

    /// Developer measurement (run with `--ignored --nocapture`): writes an MP4 whose audio
    /// is one click at exactly 0.500 s, with no priming trim, so `ffmpeg` decoding shows
    /// the encoder delay. Path is printed.
    #[test]
    #[ignore]
    fn write_priming_probe_file() {
        let sps = sps_bytes();
        let idr = annexb(&[&VPS, &sps, &PPS, &[0x26, 0x01, 0xaa]]);
        let samples = [Sample { data: &idr, pts: 0, key: true }];
        let mut pcm = vec![0i16; crate::audio::RATE as usize * 2]; // 1 s stereo
        for c in 0..2 {
            pcm[24_000 * 2 + c] = 30_000;
        }
        let aac = crate::audio::encode_aac(&pcm, 2).unwrap();
        let track = AudioTrack { name: "probe", frames: &aac.frames, channels: 2, bitrate: aac.bitrate, enabled: true, priming: 0 };
        let path = std::env::temp_dir().join("qc_priming_probe.mp4");
        write(&path, &samples, 1920, 1080, 10_000_000, &[track]).unwrap();
        println!("PROBE {} frames={}", path.display(), aac.frames.len());
    }

    fn sps_bytes() -> Vec<u8> {
        vec![
            0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00,
            0x78, 0xa0, 0x03, 0xc0, 0x80, 0x11, 0x07, 0xcb, 0x96, 0x5d, 0x29, 0x08, 0x46, 0x45, 0xd5, 0x0c, 0x05,
            0xa8, 0x08, 0x08, 0x08, 0x20, 0x00, 0x00, 0x03, 0x00, 0x20, 0x00, 0x00, 0x03, 0x03, 0xc1,
        ]
    }

    #[test]
    fn parses_nvenc_1080p_main_sps() {
        // SPS emitted by NVENC on the dev machine (HEVC Main, 1920x1080; ffprobe: level 120).
        let sps = [
            0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00,
            0x78, 0xa0, 0x03, 0xc0, 0x80, 0x11, 0x07, 0xcb, 0x96, 0x5d, 0x29, 0x08, 0x46, 0x45, 0xd5, 0x0c, 0x05,
            0xa8, 0x08, 0x08, 0x08, 0x20, 0x00, 0x00, 0x03, 0x00, 0x20, 0x00, 0x00, 0x03, 0x03, 0xc1,
        ];
        let i = parse_sps(&sps).expect("parse");
        assert_eq!(i.profile_byte & 0x1f, 1, "Main profile");
        assert_eq!(i.compat_flags, 0x6000_0000);
        assert_eq!(i.level_idc, 120);
        assert_eq!(i.chroma_format_idc, 1);
        assert_eq!((i.bit_depth_luma_minus8, i.bit_depth_chroma_minus8), (0, 0));
        assert_eq!(i.max_sub_layers, 1);
    }
}
