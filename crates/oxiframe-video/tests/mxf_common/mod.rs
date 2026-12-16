//! Builder für synthetische MXF-Dateien (OP1a, Frame-Wrapping), gemeinsam für die MXF-Tests.
#![allow(dead_code)]

pub const FRAMES: usize = 7;
/// Temporal Offsets wie im Kommentar von ffmpegs `mxf_compute_ptses_fake_index`.
pub const TEMPORAL: [i8; FRAMES] = [0, 1, 1, -2, 1, 1, -2];
pub const EXPECT_PTS: [i64; FRAMES] = [0, 3, 1, 2, 6, 4, 5];

#[derive(Clone)]
pub struct Opts {
    pub run_in: usize,
    pub long_ber: bool,
    pub fill: bool,
    pub dark: bool,
    pub rip: bool,
    pub footer_ptr: bool,
    /// 0 = Header, 1 = Body-Partitionen (je eine pro Teil), 2 = nur Footer, 3 = keiner
    pub index_at: u8,
    /// Index im Header UND Footer (doppelte Segmente)
    pub index_dup: bool,
    pub cbr: bool,
    pub cbr_with_entries: bool,
    pub wrapping: u8,
    pub ec_ul: [u8; 16],
    pub coding_ul: [u8; 16],
    pub op: [u8; 16],
    pub two_body: bool,
    pub multi_desc: bool,
}

pub const EC_MPEG: [u8; 16] = [
    0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x02, 0x0d, 0x01, 0x03, 0x01, 0x02, 0x04, 0x60, 0x01,
];
pub const EC_D10: [u8; 16] = [
    0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x01, 0x0d, 0x01, 0x03, 0x01, 0x02, 0x01, 0x01, 0x01,
];
pub const CODING_MPEG2: [u8; 16] = [
    0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x03, 0x04, 0x01, 0x02, 0x02, 0x01, 0x04, 0x03, 0x00,
];
pub const CODING_AVC: [u8; 16] = [
    0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x0a, 0x04, 0x01, 0x02, 0x02, 0x01, 0x32, 0x21, 0x01,
];
pub const OP1A: [u8; 16] = [
    0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x01, 0x0d, 0x01, 0x02, 0x01, 0x01, 0x01, 0x09, 0x00,
];
pub const OP_ATOM: [u8; 16] = [
    0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x02, 0x0d, 0x01, 0x02, 0x01, 0x10, 0x00, 0x00, 0x00,
];
pub const OP1B: [u8; 16] = [
    0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x01, 0x0d, 0x01, 0x02, 0x01, 0x01, 0x02, 0x09, 0x00,
];

impl Default for Opts {
    fn default() -> Self {
        Self {
            run_in: 0,
            long_ber: false,
            fill: false,
            dark: false,
            rip: true,
            footer_ptr: true,
            index_at: 0,
            index_dup: false,
            cbr: false,
            cbr_with_entries: false,
            wrapping: 1,
            ec_ul: EC_MPEG,
            coding_ul: CODING_MPEG2,
            op: OP1A,
            two_body: false,
            multi_desc: true,
        }
    }
}

fn ber(len: usize, long: bool) -> Vec<u8> {
    if long {
        let mut v = vec![0x84];
        v.extend_from_slice(&(len as u32).to_be_bytes());
        v
    } else if len < 0x80 {
        vec![len as u8]
    } else if len < 0x100 {
        vec![0x81, len as u8]
    } else if len < 0x10000 {
        vec![0x82, (len >> 8) as u8, len as u8]
    } else {
        vec![
            0x84,
            (len >> 24) as u8,
            (len >> 16) as u8,
            (len >> 8) as u8,
            len as u8,
        ]
    }
}

fn klv(key: &[u8; 16], val: &[u8], long: bool) -> Vec<u8> {
    let mut v = key.to_vec();
    v.extend(ber(val.len(), long));
    v.extend_from_slice(val);
    v
}

fn tag(t: u16, v: &[u8]) -> Vec<u8> {
    let mut o = t.to_be_bytes().to_vec();
    o.extend_from_slice(&(v.len() as u16).to_be_bytes());
    o.extend_from_slice(v);
    o
}

fn uid(n: u8) -> [u8; 16] {
    let mut u = [0u8; 16];
    u[0] = 0xaa;
    u[15] = n;
    u
}

fn umid(n: u8) -> [u8; 32] {
    let mut u = [0u8; 32];
    u[0] = 0x06;
    u[31] = n;
    u
}

fn batch(uids: &[[u8; 16]]) -> Vec<u8> {
    let mut v = (uids.len() as u32).to_be_bytes().to_vec();
    v.extend_from_slice(&16u32.to_be_bytes());
    for u in uids {
        v.extend_from_slice(u);
    }
    v
}

fn set_key(class: u8) -> [u8; 16] {
    [
        0x06, 0x0e, 0x2b, 0x34, 0x02, 0x53, 0x01, 0x01, 0x0d, 0x01, 0x01, 0x01, 0x01, 0x01, class,
        0x00,
    ]
}

fn rate(n: i32, d: i32) -> Vec<u8> {
    let mut v = n.to_be_bytes().to_vec();
    v.extend_from_slice(&d.to_be_bytes());
    v
}

const PICTURE_DD: [u8; 16] = [
    0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x01, 0x01, 0x03, 0x02, 0x02, 0x01, 0x00, 0x00, 0x00,
];
const SOUND_DD: [u8; 16] = [
    0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x01, 0x01, 0x03, 0x02, 0x02, 0x02, 0x00, 0x00, 0x00,
];
const BODY_SID: u32 = 1;
const INDEX_SID: u32 = 2;

pub fn payload(k: usize) -> Vec<u8> {
    let n = 60 + (k * 37) % 50;
    let mut v = vec![0x00, 0x00, 0x01, 0xb3, 0x14, 0x00, 0xb4, 0x05];
    v.extend((0..n).map(|i| (i * 7 + k * 13) as u8 | 0x01));
    v
}

fn metadata(o: &Opts) -> Vec<u8> {
    let long = o.long_ber;
    let mut m = Vec::new();
    let mut add = |class: u8, items: Vec<u8>| {
        m.extend(klv(&set_key(class), &items, long));
        if o.fill {
            m.extend(klv(
                &[
                    0x06, 0x0e, 0x2b, 0x34, 0x01, 0x01, 0x01, 0x01, 0x03, 0x01, 0x02, 0x10, 0x01,
                    0x00, 0x00, 0x00,
                ],
                &[0u8; 11],
                long,
            ));
        }
        if o.dark {
            m.extend(klv(
                &[
                    0x06, 0x0e, 0x2b, 0x34, 0x02, 0x53, 0x01, 0x01, 0x0e, 0x7f, 0x01, 0x01, 0x01,
                    0x01, 0x77, 0x00,
                ],
                &[7u8; 33],
                long,
            ));
        }
    };
    let iu = |n: u8| tag(0x3c0a, &uid(n));
    // 1 ContentStorage, 2 Material, 3 Source, 4/5 Material Tracks, 6/7 Sequences,
    // 8 SourceClip, 9/10 File Tracks, 11/12 File Sequences, 13 ECD, 14 Multi, 15 Video, 16 Sound
    let mut cs = iu(1);
    cs.extend(tag(0x1901, &batch(&[uid(2), uid(3)])));
    cs.extend(tag(0x1902, &batch(&[uid(13)])));
    add(0x18, cs);
    let mut mp = iu(2);
    mp.extend(tag(0x4401, &umid(1)));
    mp.extend(tag(0x4403, &batch(&[uid(4), uid(5)])));
    add(0x36, mp);
    let mut sp = iu(3);
    sp.extend(tag(0x4401, &umid(2)));
    sp.extend(tag(0x4403, &batch(&[uid(9), uid(10)])));
    sp.extend(tag(0x4701, &uid(if o.multi_desc { 14 } else { 15 })));
    add(0x37, sp);
    for (i, (id, num, seq, dd)) in [
        (1u32, [0x15, 0x01, 0x05, 0x00], 6u8, PICTURE_DD),
        (2, [0x16, 0x01, 0x03, 0x00], 7, SOUND_DD),
    ]
    .iter()
    .enumerate()
    {
        let mut t = iu(4 + i as u8);
        t.extend(tag(0x4801, &id.to_be_bytes()));
        t.extend(tag(0x4804, &[0; 4]));
        t.extend(tag(0x4b01, &rate(25, 1)));
        t.extend(tag(0x4b02, &0i64.to_be_bytes()));
        t.extend(tag(0x4803, &uid(*seq)));
        add(0x3b, t);
        let mut s = iu(*seq);
        s.extend(tag(0x0201, dd));
        s.extend(tag(0x1001, &batch(&[uid(if i == 0 { 8 } else { 28 })])));
        add(0x0f, s);
        let mut ft = iu(9 + i as u8);
        ft.extend(tag(0x4801, &id.to_be_bytes()));
        ft.extend(tag(0x4804, num));
        ft.extend(tag(0x4b01, &rate(25, 1)));
        ft.extend(tag(0x4803, &uid(11 + i as u8)));
        add(0x3b, ft);
        let mut fs = iu(11 + i as u8);
        fs.extend(tag(0x0201, dd));
        add(0x0f, fs);
    }
    let mut sc = iu(8);
    sc.extend(tag(0x0202, &(FRAMES as i64).to_be_bytes()));
    sc.extend(tag(0x1201, &0i64.to_be_bytes()));
    sc.extend(tag(0x1101, &umid(2)));
    sc.extend(tag(0x1102, &1u32.to_be_bytes()));
    add(0x11, sc);
    let mut sc2 = iu(28);
    sc2.extend(tag(0x0202, &(FRAMES as i64).to_be_bytes()));
    sc2.extend(tag(0x1101, &umid(2)));
    sc2.extend(tag(0x1102, &2u32.to_be_bytes()));
    add(0x11, sc2);
    let mut ecd = iu(13);
    ecd.extend(tag(0x2701, &umid(2)));
    ecd.extend(tag(0x3f06, &INDEX_SID.to_be_bytes()));
    ecd.extend(tag(0x3f07, &BODY_SID.to_be_bytes()));
    add(0x23, ecd);
    let mut vd = iu(15);
    vd.extend(tag(0x3006, &1u32.to_be_bytes()));
    vd.extend(tag(0x3004, &{
        let mut e = o.ec_ul;
        e[15] = o.wrapping;
        e
    }));
    vd.extend(tag(0x3201, &o.coding_ul));
    vd.extend(tag(0x3203, &1920u32.to_be_bytes()));
    vd.extend(tag(0x3202, &540u32.to_be_bytes()));
    vd.extend(tag(0x320c, &[1]));
    vd.extend(tag(0x320e, &rate(16, 9)));
    vd.extend(tag(0x3002, &(FRAMES as i64).to_be_bytes()));
    add(0x51, vd);
    if o.multi_desc {
        let mut sd = iu(16);
        sd.extend(tag(0x3006, &2u32.to_be_bytes()));
        sd.extend(tag(0x3004, &EC_D10));
        add(0x42, sd);
        let mut md = iu(14);
        md.extend(tag(0x3f01, &batch(&[uid(16), uid(15)])));
        add(0x44, md);
    }
    m
}

fn partition_pack(kind: u8, status: u8, o: &Opts, p: &PackFields) -> Vec<u8> {
    let key = [
        0x06, 0x0e, 0x2b, 0x34, 0x02, 0x05, 0x01, 0x01, 0x0d, 0x01, 0x02, 0x01, 0x01, kind, status,
        0x00,
    ];
    let mut v = Vec::new();
    v.extend_from_slice(&1u16.to_be_bytes());
    v.extend_from_slice(&3u16.to_be_bytes());
    v.extend_from_slice(&1u32.to_be_bytes());
    v.extend_from_slice(&p.this.to_be_bytes());
    v.extend_from_slice(&p.prev.to_be_bytes());
    v.extend_from_slice(&p.footer.to_be_bytes());
    v.extend_from_slice(&p.header_bytes.to_be_bytes());
    v.extend_from_slice(&p.index_bytes.to_be_bytes());
    v.extend_from_slice(&p.index_sid.to_be_bytes());
    v.extend_from_slice(&p.body_offset.to_be_bytes());
    v.extend_from_slice(&p.body_sid.to_be_bytes());
    v.extend_from_slice(&o.op);
    v.extend_from_slice(&1u32.to_be_bytes());
    v.extend_from_slice(&16u32.to_be_bytes());
    v.extend_from_slice(&EC_MPEG);
    klv(&key, &v, o.long_ber)
}

#[derive(Default, Clone, Copy)]
struct PackFields {
    this: u64,
    prev: u64,
    footer: u64,
    header_bytes: u64,
    index_bytes: u64,
    index_sid: u32,
    body_offset: u64,
    body_sid: u32,
}

fn index_segment(
    o: &Opts,
    start: usize,
    frames: &[(usize, u64)], // (Bild, Stream-Offset)
    fixed: Option<u32>,
) -> Vec<u8> {
    let mut it = tag(0x3c0a, &uid(100 + start as u8));
    it.extend(tag(0x3f0b, &rate(25, 1)));
    it.extend(tag(0x3f06, &INDEX_SID.to_be_bytes()));
    it.extend(tag(0x3f07, &BODY_SID.to_be_bytes()));
    it.extend(tag(0x3f0c, &(start as i64).to_be_bytes()));
    it.extend(tag(0x3f0d, &(frames.len() as i64).to_be_bytes()));
    if let Some(f) = fixed {
        it.extend(tag(0x3f05, &f.to_be_bytes()));
    }
    if fixed.is_none() || o.cbr_with_entries {
        let mut e = (frames.len() as u32).to_be_bytes().to_vec();
        e.extend_from_slice(&11u32.to_be_bytes());
        for &(k, off) in frames {
            e.push(TEMPORAL[k] as u8);
            e.push(0);
            e.push(if k == 0 {
                0x80
            } else if TEMPORAL[k] > 0 {
                0x22
            } else {
                0x33
            });
            e.extend_from_slice(&off.to_be_bytes());
        }
        it.extend(tag(0x3f0a, &e));
    }
    klv(
        &[
            0x06, 0x0e, 0x2b, 0x34, 0x02, 0x53, 0x01, 0x01, 0x0d, 0x01, 0x02, 0x01, 0x01, 0x10,
            0x01, 0x00,
        ],
        &it,
        o.long_ber,
    )
}

/// Baut die Datei und liefert (Daten, erwartete Nutzdaten-Offsets je Bild).
pub fn build(o: &Opts) -> (Vec<u8>, Vec<u64>) {
    let long = o.long_ber;
    let sys = klv(
        &[
            0x06, 0x0e, 0x2b, 0x34, 0x02, 0x05, 0x01, 0x01, 0x0d, 0x01, 0x03, 0x01, 0x04, 0x01,
            0x01, 0x00,
        ],
        &[0u8; 28],
        long,
    );
    let pic_key = [
        0x06, 0x0e, 0x2b, 0x34, 0x01, 0x02, 0x01, 0x01, 0x0d, 0x01, 0x03, 0x01, 0x15, 0x01, 0x05,
        0x00,
    ];
    let snd_key = [
        0x06, 0x0e, 0x2b, 0x34, 0x01, 0x02, 0x01, 0x01, 0x0d, 0x01, 0x03, 0x01, 0x16, 0x01, 0x03,
        0x01,
    ];
    // Content Packages; bei CBR haben alle Bilder gleiche Größe.
    let mut packages: Vec<(Vec<u8>, usize)> = Vec::new(); // (Bytes, Offset der Nutzdaten darin)
    for k in 0..FRAMES {
        let mut p = payload(k);
        if o.cbr {
            p.resize(120, 0x55);
        }
        let mut b = sys.clone();
        let mut pk = klv(&pic_key, &p, long);
        let data_off = b.len() + pk.len() - p.len();
        b.append(&mut pk);
        b.extend(klv(&snd_key, &[9u8; 40], long));
        packages.push((b, data_off));
    }
    let parts: Vec<std::ops::Range<usize>> = if o.two_body {
        vec![0..4, 4..FRAMES]
    } else {
        std::iter::once(0..FRAMES).collect()
    };
    // Stream-Offsets (Bytes seit Anfang der Essence BodySID).
    let mut stream = Vec::new();
    let mut acc = 0u64;
    for (b, _) in &packages {
        stream.push(acc);
        acc += b.len() as u64;
    }
    let cbr_size = packages[0].0.len() as u32;
    let seg = |r: std::ops::Range<usize>| -> Vec<u8> {
        let frames: Vec<(usize, u64)> = r.clone().map(|k| (k, stream[k])).collect();
        index_segment(o, r.start, &frames, o.cbr.then_some(cbr_size))
    };
    let metadata_bytes = metadata(o);
    let mut file: Vec<u8> = (0..o.run_in).map(|i| (i % 251) as u8 | 0x10).collect();
    // Run-in darf den Schlüssel nicht enthalten: `| 0x10` und kein 0x06 am Anfang einer Folge.
    let base = file.len();
    let mut offsets = vec![0u64; FRAMES];
    let mut partitions: Vec<u64> = Vec::new();
    let header_index = if o.index_at == 0 || o.index_dup {
        seg(0..FRAMES)
    } else {
        Vec::new()
    };
    let rel = |file: &Vec<u8>| (file.len() - base) as u64;

    // Header-Partition
    partitions.push(0);
    let first = PackFields {
        this: 0,
        header_bytes: metadata_bytes.len() as u64,
        index_bytes: header_index.len() as u64,
        index_sid: if header_index.is_empty() {
            0
        } else {
            INDEX_SID
        },
        ..Default::default()
    };
    // Die Footer-Position ist erst später bekannt; Header-Pack hat feste Größe, also zweimal.
    let hdr_pack_len = partition_pack(2, 4, o, &first).len();
    let mut header_at = file.len();
    file.extend(vec![0u8; hdr_pack_len]);
    file.extend_from_slice(&metadata_bytes);
    file.extend_from_slice(&header_index);

    for (pi, r) in parts.iter().enumerate() {
        let pos = rel(&file);
        partitions.push(pos);
        let body_index = if o.index_at == 1 {
            seg(r.clone())
        } else {
            Vec::new()
        };
        let pf = PackFields {
            this: pos,
            prev: *partitions
                .get(partitions.len().wrapping_sub(2))
                .unwrap_or(&0),
            footer: 0,
            index_bytes: body_index.len() as u64,
            index_sid: if body_index.is_empty() { 0 } else { INDEX_SID },
            body_offset: stream[r.start],
            body_sid: BODY_SID,
            ..Default::default()
        };
        let _ = pi;
        file.extend(partition_pack(3, 4, o, &pf));
        file.extend(body_index);
        if o.fill {
            file.extend(klv(
                &[
                    0x06, 0x0e, 0x2b, 0x34, 0x01, 0x01, 0x01, 0x01, 0x03, 0x01, 0x02, 0x10, 0x01,
                    0x00, 0x00, 0x00,
                ],
                &[0u8; 5],
                long,
            ));
        }
        for k in r.clone() {
            offsets[k] = (file.len() + packages[k].1) as u64;
            file.extend_from_slice(&packages[k].0);
        }
    }
    // Footer
    let footer_pos = rel(&file);
    partitions.push(footer_pos);
    let footer_index = if o.index_at == 2 || o.index_dup {
        seg(0..FRAMES)
    } else {
        Vec::new()
    };
    let pf = PackFields {
        this: footer_pos,
        prev: partitions[partitions.len() - 2],
        footer: footer_pos,
        index_bytes: footer_index.len() as u64,
        index_sid: if footer_index.is_empty() {
            0
        } else {
            INDEX_SID
        },
        body_offset: acc,
        ..Default::default()
    };
    file.extend(partition_pack(4, 4, o, &pf));
    file.extend(footer_index);
    if o.rip {
        let mut v = Vec::new();
        for (i, p) in partitions.iter().enumerate() {
            let sid = if i == 0 || i == partitions.len() - 1 {
                0u32
            } else {
                BODY_SID
            };
            v.extend_from_slice(&sid.to_be_bytes());
            v.extend_from_slice(&p.to_be_bytes());
        }
        let total = 16 + ber(v.len() + 4, long).len() + v.len() + 4;
        v.extend_from_slice(&(total as u32).to_be_bytes());
        file.extend(klv(
            &[
                0x06, 0x0e, 0x2b, 0x34, 0x02, 0x05, 0x01, 0x01, 0x0d, 0x01, 0x02, 0x01, 0x01, 0x11,
                0x01, 0x00,
            ],
            &v,
            long,
        ));
    }
    // Header-Pack mit Footer-Zeiger nachtragen.
    let first = PackFields {
        footer: if o.footer_ptr { footer_pos } else { 0 },
        ..first
    };
    let hp = partition_pack(2, 4, o, &first);
    assert_eq!(hp.len(), hdr_pack_len);
    file[header_at..header_at + hdr_pack_len].copy_from_slice(&hp);
    header_at = 0;
    let _ = header_at;
    (file, offsets)
}
