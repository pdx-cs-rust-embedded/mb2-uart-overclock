#![forbid(unsafe_code)]

use crc::{Crc, CRC_32_ISO_HDLC};
use uart_bench::{encode, ticks, Frame, Receiver, Run, Source, RATES, SIZE};

fn frame(seq: u32) -> Frame {
    let mut bytes = [0; SIZE];
    encode(&mut bytes, Source::Nordic, seq);
    bytes
}

#[test]
fn dividers_and_bin_boundaries() {
    let ticks_per_bit = [64, 16, 11, 10, 9, 8, 6, 5, 4, 3, 2];
    assert_eq!(RATES.len(), ticks_per_bit.len());
    for (&(baud, reg), expected) in RATES.iter().zip(ticks_per_bit) {
        assert_eq!(ticks(reg), Some(expected));
        assert_eq!((16_000_000 + expected / 2) / expected, u64::from(baud));
    }
    assert_eq!(ticks(0xfff), None);
    assert_eq!(ticks(0x2aaa_afff), Some(6));
    assert_eq!(ticks(0x2aaa_b000), Some(5));
    assert_eq!(ticks(0x5555_5fff), Some(3));
    assert_eq!(ticks(0x5555_6000), Some(2));
    assert_eq!(ticks(0x5879_4000), Some(2));
    assert!(Run::parse("tx", "5529600", None).is_err());
}

#[test]
fn finite_runs() {
    assert!(Run::parse("rx", "1000000", Some("0")).is_err());
    assert!(Run::parse("tx", "1000000", Some("131073")).is_err());
    let longest = Run::parse("duplex", "1000000", Some("131072")).unwrap();
    assert_eq!(longest.limit_us(), 2_726_054_720);
    let slow = Run::parse("duplex", "250000", Some("32768")).unwrap();
    assert_eq!(slow.limit_us(), longest.limit_us());
    assert!(Run::parse("rx", "250000", Some("32769")).is_err());
    let default = Run::parse("tx", "4000000", None).unwrap();
    assert_eq!(default.frames, 100);
    assert_eq!(default.wire_bytes(), 103800);
}

#[test]
fn known_vectors() {
    // Independent Python struct.pack and zlib.crc32 vectors.
    let mut f = frame(42);
    assert_eq!(f[..10], [0xaa, 0x91, 0x37, 0x5e, 42, 0, 0, 0, 0, 4]);
    assert_eq!(f[10..18], [0x85, 0xd2, 0x13, 0xf2, 0x24, 0xe2, 0x25, 0x80]);
    assert_eq!(
        f[SIZE - 8..],
        [0x52, 0xb8, 0x1f, 0xbc, 0xca, 0x6c, 0x8c, 0x1a]
    );
    encode(&mut f, Source::Host, 42);
    assert_eq!(f[10..18], [0x94, 0x95, 0xc8, 0, 0x89, 0x89, 0x39, 0x5d]);
    assert_eq!(
        f[SIZE - 8..],
        [0xb7, 0x5a, 0xb7, 0x80, 0xca, 0xcf, 0x32, 0x3d]
    );
}

#[test]
fn chunking_and_full_screen() {
    let mut r = Receiver::new(Source::Nordic, 10240);
    for seq in 0..10240 {
        for bytes in frame(seq).chunks(1 + seq as usize % SIZE) {
            r.feed(bytes);
        }
    }
    let stats = r.finish();
    assert!(stats.clean());
    assert_eq!(stats.bytes_per_second(1_000_000), 10 * 1024 * 1024);
}

#[test]
fn duplicates_and_reordering_cannot_cover_loss() {
    let mut r = Receiver::new(Source::Nordic, 5);
    for seq in [0, 3, 1, 3, 4] {
        r.feed(&frame(seq));
    }
    let s = r.finish();
    assert_eq!(
        (s.valid, s.missing(), s.duplicates, s.reordered),
        (4, 1, 1, 1)
    );
    assert!(!s.clean());
}

#[test]
fn missing_or_extra_tail_fails() {
    let mut r = Receiver::new(Source::Nordic, 2);
    r.feed(&frame(0));
    let s = r.finish();
    assert_eq!(s.missing(), 1);
    assert!(!s.clean());
    let mut r = Receiver::new(Source::Nordic, 1);
    r.feed(&frame(0));
    r.feed(&frame(1)[..3]);
    let s = r.finish();
    assert_eq!(s.discarded, 3);
    assert!(!s.clean());
}

#[test]
fn resynchronizes_after_insertion_deletion_and_false_sync() {
    for cut in [1, 2, 3, 4, 37, SIZE - 1] {
        let mut r = Receiver::new(Source::Nordic, 3);
        r.feed(&[9, 0xaa, 0x91, 0x37, 0x5e, 1]);
        r.feed(&frame(0));
        r.feed(&frame(1)[..cut]);
        r.feed(&frame(2));
        let s = r.finish();
        assert_eq!((s.valid, s.missing(), s.last), (2, 1, Some(2)));
        assert_eq!(s.discarded, 6 + cut as u64);
        assert!(!s.clean());
    }
}

#[test]
fn rejects_wrong_length_crc_payload_source_and_sequence() {
    let mut r = Receiver::new(Source::Nordic, 1);
    for offset in [8, 13, SIZE - 1] {
        let mut f = frame(0);
        f[offset] ^= 1;
        if offset != SIZE - 1 {
            let crc = Crc::<u32>::new(&CRC_32_ISO_HDLC).checksum(&f[..SIZE - 4]);
            f[SIZE - 4..].copy_from_slice(&crc.to_le_bytes());
        }
        r.feed(&f);
    }
    let mut echo = [0; SIZE];
    encode(&mut echo, Source::Host, 0);
    r.feed(&echo);
    r.feed(&frame(u32::MAX));
    r.feed(&frame(0));
    let s = r.finish();
    assert_eq!((s.valid, s.corrupt), (1, 5));
    assert!(!s.clean());
}
