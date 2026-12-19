# UARTE measurements and method

These measurements come from a single bench on 2026-12-18.
The [README](README.md) covers wiring and the automated
commands. Directions below are relative to the micro:bit.

## Equipment

- BBC micro:bit V2 with an nRF52833. The factory information
  registers reported variant `0x41414130`. We did not record
  the PCB revision. The on-board CMSIS-DAP probe supplied
  an independent RTT channel.
- FT232H (USB ID `0403:6014`) on a high-speed USB connection.
  Debian kernel `7.3.8+deb14-amd64` used `ftdi_sio` with a
  16 ms latency timer.
- P0 to AD1, P1 to AD0 and common ground. UARTE1 ran with
  the external high-frequency crystal oscillator (HFXO),
  H0H1 drive on TX, 8N1 and no flow control.

The initial wiring delivered no data. To check continuity,
we held FTDI TX low with a serial break and sampled the
input pins with weak pulls. Once the wiring was corrected,
P1 followed the FTDI output and Linux detected breaks when
the board pulled P0 low. One break was counted across the
transition from that test to the first short TX control.
The runner now samples Linux error counters after the board
signals readiness and before the first test byte.

## Choosing a rate

[The rate table](src/lib.rs) pairs an integer Linux request
with a Nordic BAUDRATE register value. The tick estimates
use a model extrapolated from [nRF52832 measurements][bins].
For a nonzero masked register value R, the model is

```text
R = BAUDRATE & 0xfffff000
ticks = floor(2^32 / R)
bits per second = 16,000,000 / ticks
```

| Host baud | BAUDRATE | Ticks | FTDI divisor |
| ---: | --- | ---: | ---: |
| 1000000 | `0x10000000` | 16 | 12 |
| 1454545 | `0x1745D000` | 11 | 8.25 |
| 1600000 | `0x19999000` | 10 | 7.5 |
| 1777778 | `0x1C71B000` | 9 | 6.75 |
| 2000000 | `0x20000000` | 8 | 6 |
| 2666667 | `0x2AAAA000` | 6 | 4.5 |
| 3200000 | `0x33333000` | 5 | 3.75 |
| 4000000 | `0x40000000` | 4 | 3 |
| 5333333 | `0x55555000` | 3 | 2.25 |
| 8000000 | `0x7FFFF000` | 2 | 1.5 |

The [Linux driver][driver] uses an effective 12 MHz reference
for the FT232H at these rates. The last column gives nominal
divisors. The 1.5 divisor has a special encoding. On the
Nordic side, even changing `0x55555000` to `0x55556000`
moves the prediction from three ticks to two.

The [firmware](src/firmware.rs) uses the board support crate
for pins and clocks. The HAL baud enum stops at 1 Mbaud, so
the firmware reserves UARTE1 and uses `nrf-pac` to write
the full word while disabled. It checks readback after
enabling. The [host](src/host.rs) uses `rustix` to set and
read back both speeds through Linux termios2, including
BOTHER for nonstandard rates. Neither readback measures
the bit duration on the wire.

## External receive tests

Each short run sent 100 KiB of payload in 103,800 UART
characters. At nine ticks a bit takes 562.5 ns. The board
received the entire burst correctly at that setting. It
recovered no valid packets at any faster rate we tried.

| Baud | Valid KiB | RX bytes | Framing | Breaks |
| ---: | ---: | ---: | ---: | ---: |
| 1777778 | 100 | 103800 | 0 | 0 |
| 2000000 | 0 | 0 | 0 | 0 |
| 2666667 | 0 | 44906 | 43737 | 109 |
| 2666667 (repeat) | 0 | 45160 | 43380 | 0 |
| 3200000 | 0 | 26302 | 45917 | 71 |
| 4000000 | 0 | 0 | 0 | 0 |
| 5333333 | 0 | 12934 | 29490 | 208 |

RX bytes count data delivered by EasyDMA, including bytes
the checker discarded. At 2 and 4 Mbaud the first-byte wait
expired, then STOPRX failed to produce RXTO within 100 ms.
At the other failing settings the receiver timed out after
discarding all incoming bytes. Linux finished every write.
Sticky error bits can coalesce multiple physical errors.

At 1,777,778 baud the receive-only run took 583,882 µs.
The board also passed two simultaneous 100 KiB transfers
per direction, including a repeat after the six-tick tests.
The board measured 583,883 µs in each duplex run. Linux
measured 595,176 and 595,248 µs. All data and UART error
counts were zero. These short tests cannot establish
long-term margin or reveal the internal sampling algorithm.

## External 10 MiB tests

Each run sent 10,240 packets with 10,485,760 payload bytes
and 10,629,120 total UART characters. All five runs delivered
every packet in order through sequence 10,239, with zero
data, UART, buffering or timeout errors.

| Baud | Mode | Receiver µs | Useful B/s |
| ---: | --- | ---: | ---: |
| 1000000 | TX | 106312850 | 98631 |
| 1000000 | RX | 106293632 | 98648 |
| 4000000 | TX | 26606976 | 394098 |
| 5333333 | TX | 19964171 | 525228 |
| 8000000 | TX | 13321592 | 787125 |

The short TX checks also passed at 1,777,778, 2,000,000,
4,000,000 and 5,333,333 baud. The 3,200,000 TX log was
unavailable. No external 10 MiB RX test above 1 Mbaud
was performed.

## TX timing

Each burst sent 207,600 bytes of `0x55` in 200 blocks. The
1 MHz board timer includes gaps between DMA blocks. The
effective rate counts ten line bits per character. These
measurements preceded the wiring correction. Afterward the
FT232H verified all 207,600 bytes at 4 and 5⅓ Mbaud.

| Requested baud | TX µs | Effective Mbit/s |
| ---: | ---: | ---: |
| 1000000 | 2076371 | 1.000 |
| 4000000 | 519517 | 3.996 |
| 5333333 | 389790 | 5.326 |
| 8000000 | 259879 | 7.988 |

## Single-pin loopback

UARTE1 can sample its own TX on P2. This diagnostic shares
one oscillator between TX and RX. It helped isolate the
board from the wiring and adapter. See the earlier
[loopback experiments on other nRF52 devices][loopback].

| Baud | Valid KiB of 200 | RX µs | Result |
| ---: | ---: | ---: | --- |
| 1000000 | 200 | 2087433 | Clean |
| 1454545 | 200 | 1479784 | Clean |
| 1600000 | 200 | 1322329 | Clean |
| 1777778 | 200 | 1197791 | Clean |
| 2000000 | 0 | — | RXTO timeout |

At 2 Mbaud, TX finished in 1,038,396 µs and RX delivered
zero bytes. A separate 10 MiB loopback run at 1,777,778
baud passed in 60,130,846 µs with zero errors.

## What the checker measures

The [shared protocol](src/lib.rs) uses 1,038-byte packets.
Integers are little endian. The Rust type `Frame` refers to
a test packet. One 8N1 UART character carries one byte.

| Offset | Bytes | Contents |
| ---: | ---: | --- |
| 0 | 4 | Sync marker `aa 91 37 5e` |
| 4 | 4 | Sequence number starting at zero |
| 8 | 2 | Payload length, always 1024 |
| 10 | 1024 | Deterministic pseudorandom data |
| 1034 | 4 | CRC-32/ISO-HDLC over the preceding bytes |

Payload words use xorshift32 (13, 17, 5) seeded by sequence
XOR `0xa5b68c17` for Nordic TX or `0x92e4973d` for FTDI TX.
This lets the receiver reject local echo in duplex mode.
[Protocol tests](tests/protocol.rs) include both vectors.

The receiver keeps one packet and a sequence bitmap.
It checks length, CRC and payload, then counts unique
in-range sequences. Failed candidates with intact sync
and out-of-range sequences count as corrupt. Lost sync can
show up as both discarded bytes and missing packets. A
clean run also requires the expected last sequence.

The firmware alternates RAM buffers with EasyDMA. ENDRX
starts the next receive automatically. STOPRX, RXTO and
FLUSHRX collect the tail. TX restarts in software. The
receivers allow 500 ms of quiet for trailing data. Rates
use verified payload bytes and the time from first to
last observed data, excluding the quiet period. USB
buffering affects short runs. A single read can give zero
elapsed time, in which case the tool reports zero B/s.

## Other ways to run

Use the `PORT` and `PROBE` values from the [README](README.md).
For manual control, flash in one terminal and start the host
in a second terminal. Match the mode, baud and packet count.

```sh
# Terminal 1
export PROBE_RS_PROBE="$PROBE"
UART_MODE=rx UART_BAUD=1777778 UART_FRAMES=100 \
  cargo run --release

# Terminal 2, after RTT prints "RX armed"
python3 ftdi.py "$PORT" rx 1777778 100
```

Manual RX and duplex wait up to 60 seconds for host data.
Manual TX and timing wait for button A. Start the reader
first. Set `UART_DELAY_MS` to 1 through 60000 to replace the
button with a delay. Each reset runs one burst. Stop probe-rs
with Ctrl-C after the summary. A task timeout can require a
reset because the peripheral may still own its DMA buffers.

- Set `UART_PINS=12,16` when building to use P12 for TX and
  P16 for RX. The default is `0,1`.
- For longer runs, pass 10240 for 10 MiB. The maximum is
  131072 packets per direction.
- For a scope check, try the commands below. Timing modes
  send blocks of 1,038 identical bytes. At 4 Mbaud expect
  alternating edges 250 ns apart within a block.
- If a driver lacks Linux UART counters, use `cargo host`
  in terminal 2. Check RTT separately and record that the
  Linux error counts were unavailable.

```sh
# Micro:bit to FT232H
python3 ftdi.py --flash "$PROBE" "$PORT" timing 4000000 100

# FT232H only, with the micro:bit idle
cargo host "$PORT" send55 4000000 100

# Board-only loopback. Leave P2 disconnected.
UART_MODE=loopback UART_BAUD=1777778 cargo run --release
```

[bins]: https://devzone.nordicsemi.com/cfs-file/__key/communityserver-discussions-components-files/4/nrf52832_5F00_uarte_5F00_baud_5F00_rates.txt
[loopback]: https://devzone.nordicsemi.com/f/nordic-q-a/43280/technical-question-regarding-uart-baud-rate-generator-baudrate-register-offset-0x524/458424
[driver]: https://github.com/torvalds/linux/blob/master/drivers/usb/serial/ftdi_sio.c
