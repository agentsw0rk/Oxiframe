//! MXF-Demuxer auf selbst gebauten Dateien (ohne ffmpeg): Index in Header, Body oder Footer,
//! RIP, Footer-Kette und Vorwärts-Durchlauf, Run-in, lange BER-Längen, Füll- und Dark-KLVs,
//! CBR/VBR-Index und die benannten Fehler. Der Builder bildet ein OP1a mit Frame-Wrapping nach:
//! ein Content Package je Bild aus System Item, MPEG-2-Bild und Ton.

use oxiframe_video::demux;
use oxiframe_video::mxf;
use oxiframe_video::{SliceSource, VideoError};

mod mxf_common;
use mxf_common::*;

fn check(o: &Opts) {
    let (file, offsets) = build(o);
    let t = mxf::open(&SliceSource(&file)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(t.run_in as usize, o.run_in);
    assert_eq!(t.packets.len(), FRAMES);
    assert_eq!(t.edit_rate, (25, 1));
    assert_eq!(t.time_base, (1, 25));
    assert_eq!((t.width, t.height, t.stored_height), (1920, 1080, 540));
    assert_eq!(t.aspect_ratio, Some((16, 9)));
    assert_eq!(t.first_dts, -1);
    for (k, p) in t.packets.iter().enumerate() {
        assert_eq!(p.pts, EXPECT_PTS[k], "pts {k}");
        assert_eq!(p.dts, k as i64 - 1, "dts {k}");
        assert_eq!(p.offset, offsets[k], "offset {k}");
        let want = payload(k);
        let want_len = if o.cbr { 120 } else { want.len() };
        assert_eq!(p.size as usize, want_len);
        assert_eq!(&file[p.offset as usize..p.offset as usize + 8], &want[..8]);
        assert_eq!(p.flags & demux::KEY != 0, k == 0, "key {k}");
    }
    assert_eq!(t.samples().len(), FRAMES);
}

#[test]
fn index_in_header() {
    check(&Opts::default());
}

#[test]
fn index_in_body_partitions() {
    check(&Opts {
        index_at: 1,
        two_body: true,
        ..Opts::default()
    });
}

#[test]
fn index_only_in_footer_and_duplicates() {
    check(&Opts {
        index_at: 2,
        ..Opts::default()
    });
    check(&Opts {
        index_at: 0,
        index_dup: true,
        two_body: true,
        ..Opts::default()
    });
}

#[test]
fn without_rip_chain_and_forward() {
    check(&Opts {
        rip: false,
        index_at: 2,
        two_body: true,
        ..Opts::default()
    });
    check(&Opts {
        rip: false,
        footer_ptr: false,
        index_at: 2,
        two_body: true,
        ..Opts::default()
    });
    check(&Opts {
        rip: false,
        footer_ptr: false,
        index_at: 1,
        two_body: true,
        ..Opts::default()
    });
}

#[test]
fn run_in_long_ber_fill_and_dark() {
    check(&Opts {
        run_in: 1234,
        long_ber: true,
        fill: true,
        dark: true,
        two_body: true,
        index_at: 1,
        ..Opts::default()
    });
    check(&Opts {
        run_in: 65535,
        ..Opts::default()
    });
    check(&Opts {
        multi_desc: false,
        ..Opts::default()
    });
}

#[test]
fn run_in_too_long_is_rejected() {
    let (file, _) = build(&Opts {
        run_in: 65536 + 20,
        ..Opts::default()
    });
    assert!(!mxf::probe(&SliceSource(&file)).unwrap());
    assert!(mxf::open(&SliceSource(&file)).is_err());
}

#[test]
fn cbr_index_offsets_with_entries() {
    check(&Opts {
        cbr: true,
        cbr_with_entries: true,
        ..Opts::default()
    });
}

fn err_of(o: &Opts) -> VideoError {
    let (file, _) = build(o);
    mxf::open(&SliceSource(&file)).unwrap_err()
}

fn is_unsupported(e: &VideoError, reason: &str) -> bool {
    matches!(e, VideoError::Unsupported(r, _) if r == reason)
}

#[test]
fn named_errors() {
    let e = err_of(&Opts {
        wrapping: 2,
        ..Opts::default()
    });
    assert!(is_unsupported(&e, "mxf_clip_wrapped"), "{e}");
    let e = err_of(&Opts {
        op: OP_ATOM,
        ..Opts::default()
    });
    assert!(is_unsupported(&e, "mxf_op_atom"), "{e}");
    let e = err_of(&Opts {
        op: OP1B,
        ..Opts::default()
    });
    assert!(is_unsupported(&e, "mxf_op"), "{e}");
    let e = err_of(&Opts {
        ec_ul: EC_D10,
        ..Opts::default()
    });
    assert!(is_unsupported(&e, "mxf_codec"), "{e}");
    let e = err_of(&Opts {
        coding_ul: CODING_AVC,
        ..Opts::default()
    });
    assert!(is_unsupported(&e, "mxf_codec"), "{e}");
    let e = err_of(&Opts {
        index_at: 3,
        ..Opts::default()
    });
    assert!(is_unsupported(&e, "mxf_no_index"), "{e}");
    let e = err_of(&Opts {
        cbr: true,
        ..Opts::default()
    });
    assert!(is_unsupported(&e, "mxf_no_temporal_offsets"), "{e}");
    assert!(
        e.to_string()
            .starts_with("unsupported:mxf_no_temporal_offsets")
    );
}

#[test]
fn open_via_demux_wires_mxf() {
    let (file, _) = build(&Opts::default());
    let t = demux::open(&SliceSource(&file)).unwrap();
    assert_eq!(t.container, "mxf");
    assert_eq!(t.codec, oxiframe_video::demux::Codec::Mpeg2);
    assert!(t.avcc.is_empty());
}

#[test]
fn truncated_file_is_an_error_not_a_panic() {
    let (file, _) = build(&Opts::default());
    for cut in (0..file.len()).step_by(7) {
        let _ = mxf::open(&SliceSource(&file[..cut]));
    }
}
