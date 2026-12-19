//! Wire protocol and finite-run accounting shared by the board and Linux.
#![no_std]
#![forbid(unsafe_code)]

use core::fmt;
use crc::{Crc, CRC_32_ISO_HDLC};

/// Linux request and corresponding experimental Nordic BAUDRATE value.
pub const RATES: &[(u32, u32)] = &[
    (250_000, 0x0400_0000),
    (1_000_000, 0x1000_0000),
    (1_454_545, 0x1745_d000),
    (1_600_000, 0x1999_9000),
    (1_777_778, 0x1c71_b000),
    (2_000_000, 0x2000_0000),
    (2_666_667, 0x2aaa_a000),
    (3_200_000, 0x3333_3000),
    (4_000_000, 0x4000_0000),
    (5_333_333, 0x5555_5000),
    (8_000_000, 0x7fff_f000),
];

/// Predicted 16 MHz ticks per bit, extrapolated from the nRF52832.
/// Returns `None` when the significant register bits are all zero.
pub fn ticks(register: u32) -> Option<u64> {
    (1u64 << 32).checked_div(u64::from(register & 0xffff_f000))
}

/// Useful bytes per numbered test packet.
pub const PAYLOAD: usize = 1024;
const SYNC: [u8; 4] = [0xaa, 0x91, 0x37, 0x5e];
const HEADER: usize = 10;
const END: usize = HEADER + PAYLOAD;
/// Wire bytes per packet, including the header and CRC.
pub const SIZE: usize = END + 4;
/// One test packet spans many 8N1 UART characters.
pub type Frame = [u8; SIZE];
const CRC: Crc<u32> = Crc::<u32>::new(&CRC_32_ISO_HDLC);
const MAX_FRAMES: u32 = 131_072;

/// Direction names are always from the Nordic's perspective.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Tx,
    Rx,
    Duplex,
    Timing,
    /// Board-only diagnostic with the same oscillator at both ends.
    Loopback,
}

/// Configuration shared by the two endpoints for one finite burst.
#[derive(Debug, Clone, Copy)]
pub struct Run {
    pub mode: Mode,
    pub baud: u32,
    pub register: u32,
    pub frames: u32,
}

impl Run {
    /// Validate before touching the UART. The limit bounds RAM and timer use.
    pub fn parse(mode: &str, baud: &str, frames: Option<&str>) -> Result<Self, &'static str> {
        let mode = match mode {
            "tx" => Mode::Tx,
            "rx" => Mode::Rx,
            "duplex" => Mode::Duplex,
            "timing" => Mode::Timing,
            "loopback" => Mode::Loopback,
            _ => return Err("expected tx, rx, duplex, timing or loopback"),
        };
        let baud = baud.parse().map_err(|_| "invalid baud")?;
        let &(_, register) = RATES
            .iter()
            .find(|&&(b, _)| b == baud)
            .ok_or("unsupported baud")?;
        let frames = frames
            .unwrap_or("100")
            .parse()
            .map_err(|_| "invalid packet count")?;
        if !(1..=MAX_FRAMES).contains(&frames) {
            return Err("expected 1..=131072 packets");
        }
        if baud == 250_000 && frames > 32_768 {
            return Err("expected at most 32768 packets at 250000 baud");
        }
        Ok(Self {
            mode,
            baud,
            register,
            frames,
        })
    }

    /// Total UART characters per direction, including packet overhead.
    pub fn wire_bytes(self) -> u32 {
        self.frames * SIZE as u32
    }

    /// Allow twice the predicted 8N1 duration plus a small scheduling margin.
    pub fn limit_us(self) -> u32 {
        (u64::from(self.wire_bytes()) * 20_000_000 / u64::from(self.baud) + 5_000_000) as u32
    }
}

/// Different seeds make accidental local echo fail duplex verification.
#[derive(Clone, Copy)]
pub enum Source {
    Nordic,
    Host,
}

fn words(source: Source, sequence: u32) -> impl Iterator<Item = [u8; 4]> {
    let mut x = sequence
        ^ match source {
            Source::Nordic => 0xa5b6_8c17,
            Source::Host => 0x92e4_973d,
        };
    core::iter::from_fn(move || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        Some(x.to_le_bytes())
    })
}

/// Fill one RAM buffer. All multi-byte fields are little endian.
pub fn encode(frame: &mut Frame, source: Source, sequence: u32) {
    frame[..4].copy_from_slice(&SYNC);
    frame[4..8].copy_from_slice(&sequence.to_le_bytes());
    frame[8..HEADER].copy_from_slice(&(PAYLOAD as u16).to_le_bytes());
    for (chunk, word) in frame[HEADER..END]
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(words(source, sequence))
    {
        *chunk = word;
    }
    let crc = CRC.checksum(&frame[..END]);
    frame[END..].copy_from_slice(&crc.to_le_bytes());
}

fn verify(frame: &Frame, source: Source) -> Option<u32> {
    let seq = u32::from_le_bytes(frame[4..8].try_into().unwrap());
    (frame[8..HEADER] == (PAYLOAD as u16).to_le_bytes()
        && CRC.checksum(&frame[..END]).to_le_bytes() == frame[END..]
        && frame[HEADER..END]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(words(source, seq))
            .all(|(a, b)| *a == b))
    .then_some(seq)
}

/// Only unique, in-range, verified frames contribute useful bytes.
#[derive(Default, Debug)]
pub struct Stats {
    pub wire_bytes: u64,
    pub expected: u32,
    pub valid: u32,
    pub duplicates: u32,
    pub reordered: u32,
    pub corrupt: u32,
    pub discarded: u64,
    pub last: Option<u32>,
}

impl Stats {
    /// Unseen sequence numbers, including a lost tail.
    pub fn missing(&self) -> u32 {
        self.expected - self.valid
    }

    /// Verify the stream. Check hardware errors separately at each endpoint.
    pub fn clean(&self) -> bool {
        self.missing() == 0
            && self.duplicates == 0
            && self.reordered == 0
            && self.corrupt == 0
            && self.discarded == 0
            && self.last == self.expected.checked_sub(1)
    }

    /// Verified payload throughput, or zero for a single instantaneous read.
    pub fn bytes_per_second(&self, elapsed_us: u64) -> u64 {
        (u64::from(self.valid) * PAYLOAD as u64 * 1_000_000)
            .checked_div(elapsed_us)
            .unwrap_or(0)
    }
}

impl fmt::Display for Stats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "expected={} valid={} missing={} duplicates={} reordered={} corrupt={} \
             discarded_bytes={} last={:?} wire_bytes={} useful_bytes={}",
            self.expected,
            self.valid,
            self.missing(),
            self.duplicates,
            self.reordered,
            self.corrupt,
            self.discarded,
            self.last,
            self.wire_bytes,
            self.valid * PAYLOAD as u32
        )
    }
}

/// Fixed storage even for arbitrary input. A bitmap distinguishes late arrivals
/// from duplicates without assuming an otherwise error-free sequence.
pub struct Receiver {
    source: Source,
    buf: Frame,
    used: usize,
    seen: [u32; MAX_FRAMES as usize / 32],
    next: u32,
    stats: Stats,
}

impl Receiver {
    pub fn new(source: Source, frames: u32) -> Self {
        assert!((1..=MAX_FRAMES).contains(&frames));
        Self {
            source,
            buf: [0; SIZE],
            used: 0,
            seen: [0; MAX_FRAMES as usize / 32],
            next: 0,
            stats: Stats {
                expected: frames,
                ..Stats::default()
            },
        }
    }

    /// Accept an arbitrary chunk, including a partial packet or several packets.
    pub fn feed(&mut self, mut bytes: &[u8]) {
        self.stats.wire_bytes += bytes.len() as u64;
        while !bytes.is_empty() {
            let count = bytes.len().min(SIZE - self.used);
            self.buf[self.used..self.used + count].copy_from_slice(&bytes[..count]);
            self.used += count;
            bytes = &bytes[count..];
            if self.used != SIZE {
                break;
            }
            if self.buf.starts_with(&SYNC) {
                if let Some(seq) = verify(&self.buf, self.source) {
                    self.record(seq);
                    self.used = 0;
                    continue;
                }
                self.stats.corrupt += 1;
            }
            // A deletion may have put the next sync inside this failed frame.
            // Keep even a partial sync that straddles the next read.
            let skip = self.buf[1..]
                .windows(SYNC.len())
                .position(|w| w == SYNC)
                .map_or(SIZE - SYNC.len() + 1, |offset| offset + 1);
            self.buf.copy_within(skip.., 0);
            self.used -= skip;
            self.stats.discarded += skip as u64;
        }
    }

    fn record(&mut self, seq: u32) {
        if seq >= self.stats.expected {
            self.stats.corrupt += 1;
            return;
        }
        self.stats.last = Some(seq);
        let word = &mut self.seen[(seq / 32) as usize];
        let bit = 1 << (seq % 32);
        if *word & bit != 0 {
            self.stats.duplicates += 1;
        } else {
            *word |= bit;
            self.stats.valid += 1;
            self.stats.reordered += u32::from(seq < self.next);
            self.next = self.next.max(seq + 1);
        }
    }

    /// Include incomplete trailing data even after the expected final sequence.
    pub fn finish(mut self) -> Stats {
        self.stats.discarded += self.used as u64;
        if self.buf[..self.used].starts_with(&SYNC) {
            self.stats.corrupt += 1;
        }
        self.stats
    }
}
