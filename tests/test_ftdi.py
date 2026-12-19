"""Offline checks for the Linux bench runner."""

import struct
import unittest
from unittest.mock import patch

import ftdi


class BenchTests(unittest.TestCase):
    def test_packet_default(self):
        with patch("sys.argv", ["ftdi.py", "port", "rx", "1777778"]):
            self.assertEqual(ftdi.arguments().packets, 100)

    def test_linux_counter_layout(self):
        reply = struct.pack("=20I", *range(20))
        with patch("ftdi.fcntl.ioctl", return_value=reply):
            self.assertEqual(ftdi.counters(1), (6, 7, 8, 9, 10))

    def test_host_and_driver_must_both_pass(self):
        clean = (0,) * 5
        errors = (1, 0, 0, 0, 0)
        for status, after, expected in [(0, clean, 0), (2, clean, 2), (0, errors, 1)]:
            with patch("ftdi.counters", side_effect=[clean, after]), \
                    patch("ftdi.subprocess.run") as run, patch("builtins.print"):
                run.return_value.returncode = status
                self.assertEqual(ftdi.measure(1, ["host"]), expected)

    def test_duplex_needs_both_summaries(self):
        done = "Errors { timeout: 0 }\nDone. Reset for another run."
        tx = "TX blocks=100/100 wire_bytes=103800\n"
        rx = "RX expected=100 valid=100 clean=true\n"
        self.assertTrue(ftdi.board_passed(tx + rx + done, "duplex", 100))
        self.assertTrue(ftdi.board_passed(rx + done, "rx", 100))
        self.assertTrue(ftdi.board_passed(tx + done, "tx", 100))
        for report in (rx + done, tx + done, tx + rx, tx + "clean=false\n" + done):
            self.assertFalse(ftdi.board_passed(report, "duplex", 100))
        self.assertFalse(ftdi.board_passed(tx + done, "tx", 101))
        self.assertFalse(ftdi.board_passed(rx + done.replace(": 0", ": 1"), "rx", 100))
