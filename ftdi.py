"""Measure UART transfers between a micro:bit V2 and an FT232H on Linux."""

import argparse
import fcntl
import os
from pathlib import Path
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time


HOST = "x86_64-unknown-linux-gnu"
BOARD = "thumbv7em-none-eabihf"
BITS_PER_PACKET = 1038 * 10  # Includes header, CRC, start and stop bits.


def counters(fd):
    """Read Linux serial_icounter_struct from linux/serial.h."""
    layout = struct.Struct("=20I")
    data = fcntl.ioctl(fd, termios.TIOCGICOUNT, bytes(layout.size))
    return layout.unpack(data)[6:11]


def measure(fd, command, timeout=None):
    """Count UART errors only during the host run, excluding board resets."""
    before = counters(fd)
    result = subprocess.run(command, timeout=timeout)
    after = counters(fd)
    names = ("framing", "overrun", "parity", "break", "buf_overrun")
    delta = [(end - start) % (1 << 32) for start, end in zip(before, after)]
    print("Linux UART", " ".join(f"{k}={v}" for k, v in zip(names, delta)))
    return result.returncode or int(any(delta))


def build(args):
    """Build matching binaries, checking the Rust rate table before flashing."""
    cargo = ["cargo", "build", "--release", "--locked", "--target-dir", "target"]
    subprocess.run([*cargo, "--target", HOST], check=True)
    host = Path("target", HOST, "release", "uart-bench")
    rates = subprocess.check_output([host, "rates"], text=True)
    if args.baud not in {line.split()[0] for line in rates.splitlines()}:
        sys.exit("Unsupported baud. Run cargo host rates.")

    env = dict(
        os.environ,
        UART_MODE=args.mode,
        UART_BAUD=args.baud,
        UART_FRAMES=str(args.packets),
        UART_DELAY_MS="1500",
        UART_AUTO="1",
    )
    subprocess.run([*cargo, "--target", BOARD], env=env, check=True)
    return host, Path("target", BOARD, "release", "uart-bench")


def board_passed(report, mode, packets):
    """Require the RTT completion lines for every active direction."""
    if "Done." not in report or "timeout: 0" not in report:
        return False
    if mode in ("rx", "duplex") and "clean=true" not in report:
        return False
    if mode != "rx" and f"TX blocks={packets}/{packets} " not in report:
        return False
    return True


def flash_and_run(fd, args, host_args):
    """Start the data stream only after the board announces readiness on RTT."""
    host, image = build(args)
    command = [
        "probe-rs", "run", "--chip", "nRF52833_xxAA",
        "--probe", args.flash, "--verify", "--non-interactive",
        "--no-location", "--no-timestamps", image,
    ]
    limit = 2 * args.packets * BITS_PER_PACKET / int(args.baud) + 10
    ready = "RX armed" if args.mode in ("rx", "duplex") else "TX starts"
    with tempfile.NamedTemporaryFile(dir="target") as log:
        probe = subprocess.Popen(command, stdout=log, stderr=subprocess.STDOUT)
        try:
            deadline = time.monotonic() + 30
            result = None
            while time.monotonic() < deadline:
                report = Path(log.name).read_text()
                if probe.poll() is not None or "panicked" in report or "aborted" in report:
                    return 1
                if result is None and ready in report:
                    deadline = time.monotonic() + limit
                    result = measure(fd, [host, *host_args], limit)
                    if result:
                        return result
                elif result is not None and "Done." in report:
                    return int(not board_passed(report, args.mode, args.packets))
                time.sleep(0.05)
            sys.exit("Timed out waiting for board RTT")
        finally:
            if probe.poll() is None:
                probe.send_signal(signal.SIGINT)
                try:
                    probe.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    probe.kill()
                    probe.wait()
            print(Path(log.name).read_text(), end="")


def arguments():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--flash", metavar="PROBE",
        help="replace the micro:bit firmware and run via this CMSIS-DAP probe",
    )
    parser.add_argument("port", help="Linux serial device for the FT232H")
    parser.add_argument(
        "mode", choices=["tx", "rx", "duplex", "timing", "send55"],
        help="tx and rx are relative to the micro:bit, send55 is host-only",
    )
    parser.add_argument("baud", help="integer baud rate from 'cargo host rates'")
    parser.add_argument(
        "packets", nargs="?", type=int, default=100,
        help="1 KiB payloads per direction or 1038-byte timing blocks (default 100)",
    )
    args = parser.parse_args()
    if not 1 <= args.packets <= 131072:
        parser.error("expected 1 to 131072 packets")
    if args.flash and args.mode == "send55":
        parser.error("send55 runs on the host only")
    return args


def main():
    args = arguments()
    host_args = [args.port, args.mode, args.baud, str(args.packets)]
    fd = os.open(args.port, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    try:
        if args.flash:
            counters(fd)  # Check driver support before replacing firmware.
            return flash_and_run(fd, args, host_args)
        return measure(fd, ["cargo", "host", *host_args])
    finally:
        os.close(fd)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Bench failed: {error}")
