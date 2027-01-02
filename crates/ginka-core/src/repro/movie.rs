//! QuickTime Photo-JPEG. Keep the original CEF frames and timestamp each
//! sample separately so a slow capture does not speed up the demonstration.

fn atom(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(8 + data.len());
    bytes.extend(((8 + data.len()) as u32).to_be_bytes());
    bytes.extend(kind);
    bytes.extend(data);
    bytes
}

fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

const MATRIX: [u32; 9] = [65536, 0, 0, 0, 65536, 0, 0, 0, 1 << 30];

pub(super) fn encode(frames: &[(u32, Vec<u8>)], end: u32, (w, h): (u32, u32)) -> Vec<u8> {
    let mut file = atom(b"ftyp", b"qt  \0\0\0\0qt  ");
    let count = frames.len() as u32;
    let mut times = vec![0, count];
    let mut lengths = vec![0, 0, count];
    let mut offsets = vec![0, count];
    let mut duration = 0;
    let start = file.len();
    file.extend(atom(b"mdat", &[]));
    for (i, (time, bytes)) in frames.iter().enumerate() {
        let until = frames.get(i + 1).map_or(end, |f| f.0);
        let delta = until.saturating_sub(*time).max(1);
        duration += delta;
        times.extend([1, delta]);
        lengths.push(bytes.len() as u32);
        offsets.push(file.len() as u32);
        file.extend(bytes);
    }
    let len = (file.len() - start) as u32;
    file[start..start + 4].copy_from_slice(&len.to_be_bytes());

    let mut movie = words(&[0, 0, 0, 1000, duration, 65536, 0x01000000, 0, 0]);
    movie.extend(words(&MATRIX));
    movie.extend(words(&[0, 0, 0, 0, 0, 0, 2]));
    let mut track = words(&[7, 0, 0, 1, 0, duration, 0, 0, 0, 0]);
    track.extend(words(&MATRIX));
    track.extend(words(&[w << 16, h << 16]));
    let mut jpeg = words(&[0, 1, 0, 0, 0, 0, (w << 16) | h, 72 << 16, 72 << 16, 0]);
    jpeg.extend([0, 1]);
    jpeg.extend([0; 32]);
    jpeg.extend([0, 24, 255, 255]);
    let mut table = atom(b"stsd", &[words(&[0, 1]), atom(b"jpeg", &jpeg)].concat());
    table.extend(atom(b"stts", &words(&times)));
    table.extend(atom(b"stsc", &words(&[0, 1, 1, 1, 1])));
    table.extend(atom(b"stsz", &words(&lengths)));
    table.extend(atom(b"stco", &words(&offsets)));
    let reference = atom(
        b"dref",
        &[words(&[0, 1]), atom(b"url ", &words(&[1]))].concat(),
    );
    let mut info = atom(b"vmhd", &words(&[1, 0, 0]));
    info.extend(atom(b"hdlr", b"\0\0\0\0dhlralis\0\0\0\0\0\0\0\0\0\0\0\0\0"));
    info.extend(atom(b"dinf", &reference));
    info.extend(atom(b"stbl", &table));
    let mut media = atom(b"mdhd", &words(&[0, 0, 0, 1000, duration, 0]));
    media.extend(atom(b"hdlr", b"\0\0\0\0mhlrvide\0\0\0\0\0\0\0\0\0\0\0\0\0"));
    media.extend(atom(b"minf", &info));
    let mut trak = atom(b"tkhd", &track);
    trak.extend(atom(b"mdia", &media));
    let mut moov = atom(b"mvhd", &movie);
    moov.extend(atom(b"trak", &trak));
    file.extend(atom(b"moov", &moov));
    file
}
