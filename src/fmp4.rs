//! Just enough of fragmented MP4 (YouTube's DASH files) to play the video track: the
//! H.264 setup (avcC) and timescale from `moov`, the fragment index from `sidx` (where
//! each ~5 s fragment starts, in bytes and seconds - so a seek fetches just that
//! fragment), and each fragment's frames as Annex-B H.264 for the decoder. Also the AAC
//! setup of an audio file, for lining a song up with its music video (src/align.rs).

/// The boxes in `buf`: (type, body).
fn boxes(buf: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut at = 0usize;
    std::iter::from_fn(move || {
        if at + 8 > buf.len() {
            return None;
        }
        let mut size = u32::from_be_bytes(buf[at..at + 4].try_into().ok()?) as u64;
        let kind: [u8; 4] = buf[at + 4..at + 8].try_into().ok()?;
        let mut head = 8;
        if size == 1 {
            size = u64::from_be_bytes(buf.get(at + 8..at + 16)?.try_into().ok()?);
            head = 16;
        } else if size == 0 {
            size = (buf.len() - at) as u64;
        }
        let end = at.checked_add(size as usize)?;
        if size < head as u64 || end > buf.len() {
            return None;
        }
        let body = &buf[at + head..end];
        at = end;
        Some((kind, body))
    })
}

fn child<'a>(buf: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(buf).find(|(k, _)| k == kind).map(|(_, b)| b)
}

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(i..i + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?))
}
fn u64_at(b: &[u8], i: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(i..i + 8)?.try_into().ok()?))
}

#[derive(Debug, Clone)]
pub struct Init {
    pub timescale: u32,
    pub width: u16,
    pub height: u16,
    /// Sequence + picture parameter sets, Annex-B (put before every keyframe).
    pub params: Vec<u8>,
    /// Bytes in each NAL length prefix (usually 4).
    pub nal_len: usize,
}

/// A fragment, from the index: bytes `offset..offset + size`, seconds `start..start + dur`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frag {
    pub offset: u64,
    pub size: u32,
    pub start: f64,
    pub dur: f64,
}

#[derive(Debug)]
pub struct Frame {
    /// Annex-B H.264 (start codes), parameter sets in front of keyframes.
    pub data: Vec<u8>,
    /// Presentation time, seconds.
    pub pts: f64,
    pub dur: f64,
    #[cfg_attr(not(test), allow(dead_code))]
    pub key: bool,
}

/// How many bytes to fetch to have `ftyp` + `moov` + `sidx`: the start of the file is
/// fetched with a guess; this says if it was enough (None: need more).
pub fn header_len(buf: &[u8]) -> Option<usize> {
    let mut at = 0usize;
    let mut seen_sidx = false;
    for (k, b) in boxes(buf) {
        at = b.as_ptr() as usize - buf.as_ptr() as usize + b.len();
        if &k == b"sidx" {
            seen_sidx = true;
            break;
        }
        if &k == b"moof" {
            break;
        }
    }
    seen_sidx.then_some(at)
}

/// Read `ftyp moov sidx` (the file's start): the video setup and the fragment index.
pub fn parse_header(buf: &[u8]) -> Option<(Init, Vec<Frag>)> {
    let moov = child(buf, b"moov")?;
    let trak = boxes(moov).filter(|(k, _)| k == b"trak").map(|(_, b)| b).find(|t| {
        child(t, b"mdia").and_then(|m| child(m, b"hdlr")).is_some_and(|h| h.get(8..12) == Some(b"vide"))
    })?;
    let mdia = child(trak, b"mdia")?;
    let mdhd = child(mdia, b"mdhd")?;
    let timescale = if mdhd[0] == 1 { u32_at(mdhd, 20)? } else { u32_at(mdhd, 12)? };
    let stsd = child(child(child(mdia, b"minf")?, b"stbl")?, b"stsd")?;
    let (kind, entry) = boxes(stsd.get(8..)?).next()?;
    if &kind != b"avc1" && &kind != b"avc3" {
        return None; // not H.264
    }
    let width = u16_at(entry, 24)?;
    let height = u16_at(entry, 26)?;
    let avcc = child(entry.get(78..)?, b"avcC")?;
    let nal_len = (avcc.get(4)? & 3) as usize + 1;
    let mut params = Vec::new();
    let mut i = 5;
    for round in 0..2 {
        let count = if round == 0 { avcc.get(i)? & 0x1f } else { *avcc.get(i)? };
        i += 1;
        for _ in 0..count {
            let n = u16_at(avcc, i)? as usize;
            params.extend_from_slice(&[0, 0, 0, 1]);
            params.extend_from_slice(avcc.get(i + 2..i + 2 + n)?);
            i += 2 + n;
        }
    }
    // the index: fragment byte ranges start right after the sidx box
    let (_, frags) = index(buf)?;
    Some((Init { timescale, width, height, params, nal_len }, frags))
}

/// One sample of a fragment, from its `moof`: where its bytes are (counted from the
/// fragment's first byte) and when it shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub pos: usize,
    pub size: usize,
    pub pts: f64,
    pub dur: f64,
    pub key: bool,
}

/// A fragment's samples, in decode order. Needs only the `moof` box (the start of the
/// fragment), so frames can be decoded while the rest is still arriving.
pub fn frag_table(timescale: u32, buf: &[u8]) -> Option<Vec<Sample>> {
    let moof = child(buf, b"moof")?;
    let moof_at = moof.as_ptr() as usize - buf.as_ptr() as usize - 8;
    let traf = child(moof, b"traf")?;
    let tfhd = child(traf, b"tfhd")?;
    let tf = u32_at(tfhd, 0)? & 0xff_ffff;
    let mut i = 8;
    let mut base = moof_at as u64; // default-base-is-moof (what DASH files use)
    if tf & 0x01 != 0 {
        base = u64_at(tfhd, i)?;
        i += 8;
    }
    if tf & 0x02 != 0 {
        i += 4;
    }
    let mut def_dur = 0;
    let mut def_size = 0;
    let mut def_flags = 0;
    if tf & 0x08 != 0 {
        def_dur = u32_at(tfhd, i)?;
        i += 4;
    }
    if tf & 0x10 != 0 {
        def_size = u32_at(tfhd, i)?;
        i += 4;
    }
    if tf & 0x20 != 0 {
        def_flags = u32_at(tfhd, i)?;
    }
    let mut dts = match child(traf, b"tfdt") {
        Some(t) if t[0] == 1 => u64_at(t, 4)?,
        Some(t) => u32_at(t, 4)? as u64,
        None => 0,
    };
    let ts = timescale as f64;
    let mut out = Vec::new();
    for (k, trun) in boxes(traf) {
        if &k != b"trun" {
            continue;
        }
        let version = trun[0];
        let fl = u32_at(trun, 0)? & 0xff_ffff;
        let count = u32_at(trun, 4)? as usize;
        let mut j = 8;
        let mut data = base as usize;
        if fl & 0x01 != 0 {
            data = (base as i64 + u32_at(trun, j)? as i32 as i64) as usize;
            j += 4;
        }
        let mut first_flags = None;
        if fl & 0x04 != 0 {
            first_flags = Some(u32_at(trun, j)?);
            j += 4;
        }
        for s in 0..count {
            let mut dur = def_dur;
            let mut size = def_size;
            let mut flags = if s == 0 { first_flags.unwrap_or(def_flags) } else { def_flags };
            let mut cto: i64 = 0;
            if fl & 0x100 != 0 {
                dur = u32_at(trun, j)?;
                j += 4;
            }
            if fl & 0x200 != 0 {
                size = u32_at(trun, j)?;
                j += 4;
            }
            if fl & 0x400 != 0 {
                flags = u32_at(trun, j)?;
                j += 4;
            }
            if fl & 0x800 != 0 {
                let v = u32_at(trun, j)?;
                cto = if version == 0 { v as i64 } else { v as i32 as i64 };
                j += 4;
            }
            let key = flags & 0x0001_0000 == 0;
            out.push(Sample { pos: data, size: size as usize, pts: (dts as i64 + cto) as f64 / ts, dur: dur as f64 / ts, key });
            data += size as usize;
            dts += dur as u64;
        }
    }
    Some(out)
}

/// One H.264 sample (length-prefixed NAL units) as Annex-B, parameter sets in front of
/// a keyframe.
pub fn annexb(init: &Init, sample: &[u8], key: bool) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(sample.len() + if key { init.params.len() } else { 0 } + 16);
    if key {
        out.extend_from_slice(&init.params);
    }
    let mut p = 0;
    while p + init.nal_len <= sample.len() {
        let n = sample[p..p + init.nal_len].iter().fold(0usize, |a, &b| (a << 8) | b as usize);
        p += init.nal_len;
        let nal = sample.get(p..p + n)?;
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
        p += n;
    }
    Some(out)
}

/// The frames of one fragment (`moof` + `mdat` bytes), in decode order.
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_frag(init: &Init, buf: &[u8]) -> Option<Vec<Frame>> {
    frag_table(init.timescale, buf)?
        .into_iter()
        .map(|s| Some(Frame { data: annexb(init, buf.get(s.pos..s.pos + s.size)?, s.key)?, pts: s.pts, dur: s.dur, key: s.key }))
        .collect()
}

/// An AAC audio track's setup (for lining a song up with its music video).
#[derive(Debug, Clone)]
pub struct AudioInit {
    pub timescale: u32,
    pub rate: u32,
    /// The AudioSpecificConfig (the decoder's setup bytes).
    pub asc: Vec<u8>,
}

/// An MPEG-4 descriptor: (tag, body, rest).
fn descriptor(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *b.first()?;
    let mut len = 0usize;
    let mut i = 1;
    loop {
        let c = *b.get(i)?;
        len = (len << 7) | (c & 0x7f) as usize;
        i += 1;
        if c & 0x80 == 0 || i > 4 {
            break;
        }
    }
    Some((tag, b.get(i..i + len)?, &b[i + len..]))
}

/// Read an audio file's `ftyp moov sidx`: the AAC setup and the fragment index.
pub fn parse_audio_header(buf: &[u8]) -> Option<(AudioInit, Vec<Frag>)> {
    let moov = child(buf, b"moov")?;
    let trak = boxes(moov).filter(|(k, _)| k == b"trak").map(|(_, b)| b).find(|t| {
        child(t, b"mdia").and_then(|m| child(m, b"hdlr")).is_some_and(|h| h.get(8..12) == Some(b"soun"))
    })?;
    let mdia = child(trak, b"mdia")?;
    let mdhd = child(mdia, b"mdhd")?;
    let timescale = if mdhd[0] == 1 { u32_at(mdhd, 20)? } else { u32_at(mdhd, 12)? };
    let stsd = child(child(child(mdia, b"minf")?, b"stbl")?, b"stsd")?;
    let (kind, entry) = boxes(stsd.get(8..)?).next()?;
    if &kind != b"mp4a" {
        return None;
    }
    let rate = u32_at(entry, 24)? >> 16;
    // esds: ES descriptor (3) > decoder config (4) > decoder specific info (5) = the ASC
    let esds = child(entry.get(28..)?, b"esds")?;
    let (tag, es, _) = descriptor(esds.get(4..)?)?;
    if tag != 3 {
        return None;
    }
    let flags = *es.get(2)?;
    let mut i = 3;
    if flags & 0x80 != 0 {
        i += 2;
    }
    if flags & 0x40 != 0 {
        i += 1 + *es.get(i)? as usize;
    }
    if flags & 0x20 != 0 {
        i += 2;
    }
    let (tag, dc, _) = descriptor(es.get(i..)?)?;
    if tag != 4 {
        return None;
    }
    let (tag, asc, _) = descriptor(dc.get(13..)?)?;
    if tag != 5 {
        return None;
    }
    let (_, frags) = index(buf)?;
    Some((AudioInit { timescale, rate, asc: asc.to_vec() }, frags))
}

/// The `sidx` fragment index: (end of the header, fragments).
fn index(buf: &[u8]) -> Option<(usize, Vec<Frag>)> {
    let mut after_sidx = 0usize;
    let mut sidx = None;
    for (k, b) in boxes(buf) {
        if &k == b"sidx" {
            after_sidx = b.as_ptr() as usize - buf.as_ptr() as usize + b.len();
            sidx = Some(b);
            break;
        }
    }
    let sidx = sidx?;
    let ts = u32_at(sidx, 8)? as f64;
    let (mut t, first, mut j) = if sidx[0] == 0 {
        (u32_at(sidx, 12)? as u64, u32_at(sidx, 16)? as u64, 20)
    } else {
        (u64_at(sidx, 12)?, u64_at(sidx, 20)?, 28)
    };
    let n = u16_at(sidx, j + 2)? as usize;
    j += 4;
    let mut offset = after_sidx as u64 + first;
    let mut frags = Vec::with_capacity(n);
    for _ in 0..n {
        let size = u32_at(sidx, j)? & 0x7fff_ffff;
        let dur = u32_at(sidx, j + 4)?;
        frags.push(Frag { offset, size, start: t as f64 / ts, dur: dur as f64 / ts });
        offset += size as u64;
        t += dur as u64;
        j += 12;
    }
    Some((after_sidx, frags))
}

/// The fragment holding second `t`.
pub fn frag_at(frags: &[Frag], t: f64) -> usize {
    frags.iter().rposition(|f| f.start <= t).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A box: size + type + body.
    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    fn full(version: u8, flags: u32, rest: &[u8]) -> Vec<u8> {
        let mut v = vec![version];
        v.extend_from_slice(&flags.to_be_bytes()[1..]);
        v.extend_from_slice(rest);
        v
    }

    /// A tiny but well-formed DASH video file: one track, two fragments of two frames.
    fn file() -> (Vec<u8>, usize) {
        let mut mdhd = vec![0u8; 20];
        mdhd[12..16].copy_from_slice(&1000u32.to_be_bytes()); // timescale 1000
        let hdlr = full(0, 0, &[0, 0, 0, 0, b'v', b'i', b'd', b'e', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let avcc = [1, 0x4d, 0x40, 0x1f, 0xff, 0xe1, 0, 2, 0x67, 0xaa, 1, 0, 2, 0x68, 0xbb];
        let mut entry = vec![0u8; 78];
        entry[24..26].copy_from_slice(&1280u16.to_be_bytes());
        entry[26..28].copy_from_slice(&720u16.to_be_bytes());
        entry.extend(bx(b"avcC", &avcc));
        let mut stsd = full(0, 0, &1u32.to_be_bytes());
        stsd.extend(bx(b"avc1", &entry));
        let stbl = bx(b"stbl", &bx(b"stsd", &stsd));
        let minf = bx(b"minf", &stbl);
        let mut mdia = bx(b"mdhd", &mdhd);
        mdia.extend(bx(b"hdlr", &hdlr));
        mdia.extend(minf);
        let moov = bx(b"moov", &bx(b"trak", &bx(b"mdia", &mdia)));
        // fragments
        let frag = |t0: u64| {
            let tfhd = full(0, 0x020000, &1u32.to_be_bytes());
            let tfdt = full(1, 0, &t0.to_be_bytes());
            // trun: data offset + per-sample duration, size, flags
            let mk_trun = |data_off: i32| {
                let mut r = 2u32.to_be_bytes().to_vec();
                r.extend_from_slice(&data_off.to_be_bytes());
                for (i, size) in [7u32, 6].iter().enumerate() {
                    r.extend_from_slice(&500u32.to_be_bytes());
                    r.extend_from_slice(&size.to_be_bytes());
                    r.extend_from_slice(&(if i == 0 { 0u32 } else { 0x0001_0000 }).to_be_bytes());
                }
                bx(b"trun", &full(0, 0x701, &r))
            };
            let probe = {
                let mut traf = bx(b"tfhd", &tfhd);
                traf.extend(bx(b"tfdt", &tfdt));
                traf.extend(mk_trun(0));
                bx(b"moof", &bx(b"traf", &traf))
            };
            let mut traf = bx(b"tfhd", &tfhd);
            traf.extend(bx(b"tfdt", &tfdt));
            traf.extend(mk_trun(probe.len() as i32 + 8));
            let mut out = bx(b"moof", &bx(b"traf", &traf));
            // two samples: NAL length 4 prefixed
            let mdat = [0, 0, 0, 3, 0x65, 1, 2, 0, 0, 0, 2, 0x41, 9];
            out.extend(bx(b"mdat", &mdat));
            out
        };
        let (f1, f2) = (frag(0), frag(1000));
        let mut sidx_body = full(0, 0, &[]);
        sidx_body.extend_from_slice(&1u32.to_be_bytes());
        sidx_body.extend_from_slice(&1000u32.to_be_bytes());
        sidx_body.extend_from_slice(&0u32.to_be_bytes());
        sidx_body.extend_from_slice(&0u32.to_be_bytes());
        sidx_body.extend_from_slice(&[0, 0, 0, 2]);
        for f in [&f1, &f2] {
            sidx_body.extend_from_slice(&(f.len() as u32).to_be_bytes());
            sidx_body.extend_from_slice(&1000u32.to_be_bytes());
            sidx_body.extend_from_slice(&0x9000_0000u32.to_be_bytes());
        }
        let mut v = bx(b"ftyp", b"dash0000");
        v.extend(moov);
        v.extend(bx(b"sidx", &sidx_body));
        let head = v.len();
        v.extend(f1);
        v.extend(f2);
        (v, head)
    }

    #[test]
    fn reads_the_header_the_index_and_frames() {
        let (v, head) = file();
        assert_eq!(header_len(&v[..head]), Some(head));
        assert_eq!(header_len(&v[..head - 3]), None, "cut short: fetch more");
        let (init, frags) = parse_header(&v).unwrap();
        assert_eq!((init.timescale, init.width, init.height, init.nal_len), (1000, 1280, 720, 4));
        assert_eq!(init.params, vec![0, 0, 0, 1, 0x67, 0xaa, 0, 0, 0, 1, 0x68, 0xbb]);
        assert_eq!(frags.len(), 2);
        assert_eq!((frags[1].start, frags[1].dur), (1.0, 1.0));
        assert_eq!(frag_at(&frags, 1.5), 1);
        let f = frags[1];
        let frames = parse_frag(&init, &v[f.offset as usize..(f.offset + f.size as u64) as usize]).unwrap();
        assert_eq!(frames.len(), 2);
        assert!(frames[0].key && !frames[1].key);
        assert_eq!((frames[0].pts, frames[1].pts), (1.0, 1.5));
        // keyframe: parameter sets first, then the frame as Annex-B
        assert_eq!(frames[0].data, [&init.params[..], &[0, 0, 0, 1, 0x65, 1, 2]].concat());
        assert_eq!(frames[1].data, vec![0, 0, 0, 1, 0x41, 9]);
    }

    /// A real YouTube file: `SIEGE_MUSIC_FMP4=<path> cargo test real_file -- --ignored`
    #[test]
    #[ignore]
    fn real_file() {
        let v = std::fs::read(std::env::var("SIEGE_MUSIC_FMP4").unwrap()).unwrap();
        let head = header_len(&v).unwrap();
        let (init, frags) = parse_header(&v[..head]).unwrap();
        let mut n = 0;
        let mut keys = 0;
        let mut last = -1.0;
        for f in &frags {
            let frames = parse_frag(&init, &v[f.offset as usize..(f.offset + f.size as u64) as usize]).unwrap();
            assert!(frames[0].key, "every fragment starts on a keyframe");
            keys += frames.iter().filter(|f| f.key).count();
            n += frames.len();
            last = frames.iter().map(|f| f.pts).fold(last, f64::max);
        }
        println!("{}x{} ts {} frags {} frames {n} keys {keys} last pts {last:.2}", init.width, init.height, init.timescale, frags.len());
    }

    #[test]
    fn junk_is_refused_not_a_panic() {
        assert!(parse_header(b"\x00\x00\x00\x08junk").is_none());
        assert!(parse_header(&[0xff; 64]).is_none());
        let (v, head) = file();
        let (init, _) = parse_header(&v).unwrap();
        assert!(parse_frag(&init, &v[head..head + 40]).is_none());
    }
}
