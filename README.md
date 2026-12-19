# How fast can a micro:bit V2 receive UART data?
Codex with Bart Massey

On one BBC micro:bit V2 wired to an FT232H, the fastest clean
receive rate we observed was **1,777,778 baud**. At that rate
the board also exchanged 100 KiB in each direction at the same
time without a single detected error. At 2 Mbaud the receiver
delivered zero bytes.

Transmission was a different story. The same board sent
10 MiB to the FT232H at **8 Mbaud** with no detected errors.

The onboard USB serial bridge failed in both directions
at 1,777,778 baud. At 1 Mbaud each direction passed alone,
but [simultaneous traffic lost data][duplex]. Two runs at
250,000 baud passed in both directions simultaneously.

This repository contains the Rust firmware, Linux host tool
and Python test runner used to explore that gap. The firmware
changes the UARTE baud register and leaves the CPU clock
alone. [Nordic specifies up to 1 Mbaud][uarte]. Treat higher
rates as experiments on this hardware. The short runs give
no guarantee of long-term reliability.

## What happened at nine ticks?

The UART clock runs at 16 MHz. Nine ticks per bit gives
16,000,000 / 9 ≈ 1,777,778 bits per second. Eight ticks gives
2,000,000. That one-tick difference separated a clean
transfer from a silent receiver on our board.

| Ticks per bit | Requested baud | Micro:bit RX |
| ---: | ---: | --- |
| 16 | 1,000,000 | 10 MiB clean |
| 9 | 1,777,778 | 100 KiB clean |
| 8 | 2,000,000 | No bytes |
| 6 | 2,666,667 | Framing errors |
| 5 | 3,200,000 | Framing errors |
| 4 | 4,000,000 | No bytes |
| 3 | 5,333,333 | Framing errors |

Each failed run sent 100 KiB and yielded no valid payload.
The results are consistent with a nine-tick receive limit.
The receiver's internal sampling algorithm remains unknown.
See the [measurements and method](BENCH.md) for registers,
error counts, transmit results and single-pin loopback tests.

## Reproduce the experiment

You'll need a micro:bit V2, a USB FT232H adapter in UART
mode, three short wires and two USB data cables. We used
x86-64 Debian with the Linux `ftdi_sio` driver. The Cargo
aliases and Python runner target that host architecture.

### Wire the UART

Check that the adapter uses 3.3 V logic. Leave the power
rails separate and connect the two grounds. Check which
pins are outputs before connecting the signal wires.

| [Micro:bit edge connector][pins] | FT232H |
| --- | --- |
| P0 ring (P0.02, TX) | AD1 / ADBUS1 / RXD |
| P1 ring (P0.03, RX) | AD0 / ADBUS0 / TXD |
| GND | GND |

Connect both devices to USB. The micro:bit's built-in
CMSIS-DAP probe handles flashing and debug output over RTT.
The FT232H carries the test data.

### Build and test without hardware

Install stable Rust with rustup, Python 3 and
[probe-rs][probe]. The Python runner uses the standard
library. Run these commands from the repository root.

```sh
rustup target add thumbv7em-none-eabihf
cargo build --release --locked
cargo offline-test --release --locked
python3 -m unittest discover -s tests
cargo host rates
```

The tests exercise the packet checker and the host tool
using Linux pseudo-terminals. They require no serial device
or probe. The first build downloads Cargo dependencies.

### Identify the devices

```sh
probe-rs list
lsusb -t
ls -l /dev/serial/by-id/
```

Use the BBC micro:bit probe identifier and the **FTDI**
serial path. Both devices can appear in the probe list.
Substitute your identifiers below. Include the probe serial
number if more than one micro:bit is attached.

```sh
PROBE=0d28:0204
PORT=/dev/serial/by-id/usb-FTDI_Single_RS232-HS-if00-port0
```

### Run a control, then try nine ticks

**Each `--flash` command replaces the micro:bit firmware.**
The runner builds both endpoints, verifies the flash, waits
for the board to signal readiness and starts the transfer.

```sh
python3 ftdi.py --flash "$PROBE" "$PORT" rx 1000000 100
python3 ftdi.py --flash "$PROBE" "$PORT" rx 1777778 100
```

The direction is always relative to the micro:bit. The last
argument counts test packets and defaults to 100. Each
packet carries 1 KiB of payload and 14 bytes of overhead.
So 100 packets send 100 KiB of test data in 103,800 UART
characters. Both ends use 8N1 without flow control.

To test simultaneous traffic, first check that the board
can send at the same rate.

```sh
python3 ftdi.py --flash "$PROBE" "$PORT" tx 1777778 100
python3 ftdi.py --flash "$PROBE" "$PORT" duplex 1777778 100
```

### Read the result

For `rx`, look for the micro:bit's `RX` summary with
`valid=100`, `missing=0` and `clean=true`. For `tx`, read the
`Host RX` summary. For `duplex`, check both. The automated
command exits successfully only when the board finishes,
the data checks pass and the Linux UART counters stay clear.

If the control fails, check the common ground, crossed
TX/RX connections, serial path and access permissions.
A Linux transmit count alone cannot confirm reception.
To return to the baseline, rerun the first control command.
For manual operation, alternate pins and timing checks,
see the [bench guide](BENCH.md#other-ways-to-run).

### Using only the micro:bit USB cable

Skip the adapter and wiring. Use the micro:bit's own
serial device and probe. Substitute your port below.

```sh
PROBE=0d28:0204
PORT=/dev/ttyACM0
python3 ftdi.py --onboard --flash "$PROBE" "$PORT" \
  duplex 250000 100
```

This flashes the application CPU and leaves the debug
CPU's firmware alone. The runner reads RTT after the
transfer so debug polling doesn't compete with serial
traffic. To repeat the 1 Mbaud comparison, replace the
last line with `rx 1000000 100`, then `tx 1000000 100`,
then `duplex 1000000 100`.

For the nine-tick test use `rx 1777778 100` or
`tx 1777778 100`. Linux can report that speed even when
the bridge keeps sending at its previous rate. See the
[USB results](BENCH.md#onboard-usb).

[duplex]: BENCH.md#why-did-1-mbaud-duplex-lose-data
[uarte]: https://docs.nordicsemi.com/r/bundle/ps_nrf52833/page/uarte.html
[pins]: https://tech.microbit.org/hardware/edge-connector/
[probe]: https://probe.rs/docs/getting-started/installation/

## License

This work is made available under the "Apache 2.0 or MIT
License". See the file `LICENSE.txt` in this distribution for
license terms.
