//! Linux termios2 reader/writer. Mode names refer to the board.
use std::{
    env,
    error::Error,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    time::{Duration, Instant},
};

use rustix::{
    event::{poll, PollFd, PollFlags, Timespec},
    fs::OFlags,
    termios::{self, ControlModes as C, InputModes, OptionalActions, QueueSelector},
};
use uart_bench::{encode, ticks, Mode, Receiver, Run, Source, RATES, SIZE};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const USAGE: &str = "cargo host PORT tx|rx|duplex|timing|send55 BAUD [PACKETS]
       cargo host rates

Directions are relative to the micro:bit. Each packet carries 1 KiB
of test data. The default is 100 packets. Timing modes send 1038
bytes of 0x55 per block.";

fn open(path: &str, baud: u32) -> Result<File> {
    let port = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags((OFlags::NOCTTY | OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    let mut settings = termios::tcgetattr(&port)?;
    settings.make_raw();
    settings.input_modes = InputModes::empty();
    settings.control_modes = C::CS8 | C::CLOCAL | C::CREAD;
    // rustix clears CBAUD and CIBAUD, using BOTHER for nonstandard rates.
    settings.set_speed(baud)?;
    termios::tcsetattr(&port, OptionalActions::Now, &settings)?;
    let actual = termios::tcgetattr(&port)?;
    let (input, output) = (actual.input_speed(), actual.output_speed());
    let mask = C::CSIZE | C::CSTOPB | C::PARENB | C::CRTSCTS | C::CREAD | C::CLOCAL;
    if (input, output) != (baud, baud)
        || actual.control_modes & mask != C::CS8 | C::CREAD | C::CLOCAL
        || actual.input_modes != settings.input_modes
        || actual.local_modes != settings.local_modes
        || actual.output_modes != settings.output_modes
    {
        return Err(format!(
            "termios readback mismatch: requested {baud}, input={input} output={output} flags={:?}",
            actual.control_modes
        )
        .into());
    }
    termios::tcflush(&port, QueueSelector::IFlush)?;
    eprintln!("{path} input={input} output={output} raw 8N1, flow control off");
    Ok(port)
}

pub fn run() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    if args == ["--help"] || args == ["-h"] {
        println!("{USAGE}");
        return Ok(());
    }
    if args == ["rates"] {
        for &(baud, register) in RATES {
            println!(
                "{baud:>7}  {register:#010x}  predicted ticks/bit={}",
                ticks(register).unwrap()
            );
        }
        return Ok(());
    }
    if !(3..=4).contains(&args.len()) {
        return Err(USAGE.into());
    }
    let send55 = args[1] == "send55";
    let run = Run::parse(
        if send55 { "rx" } else { &args[1] },
        &args[2],
        args.get(3).map(String::as_str),
    )?;
    if run.mode == Mode::Loopback {
        return Err("loopback is a standalone firmware diagnostic".into());
    }
    let port = open(&args[0], run.baud)?;
    transfer(port, run, send55)
}

fn transfer(mut port: File, run: Run, send55: bool) -> Result<()> {
    let receiving = run.mode != Mode::Rx;
    let sending = matches!(run.mode, Mode::Rx | Mode::Duplex);
    let mut receiver = Receiver::new(Source::Nordic, run.frames);
    let mut incoming = [0; 16_384];
    let mut outgoing = [0x55; SIZE];
    let mut sent = 0;
    let mut offset = 0;
    let mut received = 0u64;
    let mut wrong = 0u64;

    if !sending {
        eprintln!("Reader armed. Waiting for TX (press A for manual start).");
    }
    let armed = Instant::now();
    let mut first = None;
    let mut last = armed;
    let mut deadline = armed + Duration::from_secs(60);
    let limit = Duration::from_micros(run.limit_us().into());
    if sending {
        deadline = armed + limit;
    }
    let mut timed_out = false;
    loop {
        let writing = sending && sent < run.frames;
        if !writing
            && (!receiving || (first.is_some() && last.elapsed() >= Duration::from_millis(500)))
        {
            break;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        let mut flags = PollFlags::empty();
        if receiving {
            flags |= PollFlags::IN;
        }
        if writing {
            flags |= PollFlags::OUT;
        }
        let mut fds = [PollFd::new(&port, flags)];
        let timeout = Timespec {
            tv_sec: 0,
            tv_nsec: 50_000_000,
        };
        match poll(&mut fds, Some(&timeout)) {
            Err(rustix::io::Errno::INTR) => continue,
            other => other?,
        };
        let ready = fds[0].revents();
        if ready.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL) {
            return Err(format!("serial port error: {ready:?}").into());
        }
        if ready.contains(PollFlags::IN) {
            match port.read(&mut incoming) {
                Ok(0) => return Err("serial port closed".into()),
                Ok(n) => {
                    last = Instant::now();
                    if first.is_none() && !sending {
                        deadline = last + limit;
                    }
                    first.get_or_insert(last);
                    received += n as u64;
                    if run.mode == Mode::Timing {
                        wrong += incoming[..n].iter().filter(|&&b| b != 0x55).count() as u64;
                    } else {
                        receiver.feed(&incoming[..n]);
                    }
                }
                Err(e) if retry(&e) => {}
                Err(e) => return Err(e.into()),
            }
        }
        if ready.contains(PollFlags::OUT) {
            if offset == 0 && !send55 {
                encode(&mut outgoing, Source::Host, sent);
            }
            match port.write(&outgoing[offset..]) {
                Ok(0) => return Err("serial write stalled".into()),
                Ok(n) => {
                    offset += n;
                    if offset == SIZE {
                        sent += 1;
                        offset = 0;
                    }
                }
                Err(e) if retry(&e) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    if sending {
        if timed_out {
            termios::tcflush(&port, QueueSelector::OFlush)?;
        } else {
            termios::tcdrain(&port)?;
        }
        println!(
            "Host TX blocks={sent}/{} wire_bytes={} (check board RTT for RX results)",
            run.frames,
            sent as usize * SIZE + offset
        );
    }
    let mut clean = !timed_out;
    if receiving {
        let us = last.duration_since(first.unwrap_or(armed)).as_micros() as u64;
        if run.mode == Mode::Timing {
            println!(
                "0x55 expected_bytes={} received={received} wrong={wrong} elapsed_us={us}",
                run.wire_bytes()
            );
            clean &= received == u64::from(run.wire_bytes()) && wrong == 0;
        } else {
            let stats = receiver.finish();
            println!(
                "Host RX {stats} elapsed_us={us} useful_B/s={}",
                stats.bytes_per_second(us)
            );
            clean &= stats.clean();
        }
    }
    if timed_out {
        Err("run timed out".into())
    } else if !clean {
        Err("stream verification failed".into())
    } else {
        Ok(())
    }
}

fn retry(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};

    fn pair(baud: u32) -> (File, File) {
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&master).unwrap();
        unlockpt(&master).unwrap();
        let path = ptsname(&master, Vec::new()).unwrap();
        let port = open(path.to_str().unwrap(), baud).unwrap();
        (master.into(), port)
    }

    #[test]
    fn termios_readback_at_all_rates() {
        for &(baud, _) in RATES {
            let (_master, port) = pair(baud);
            let settings = termios::tcgetattr(port).unwrap();
            assert_eq!(settings.input_speed(), baud);
            assert_eq!(settings.output_speed(), baud);
        }
    }

    #[test]
    fn duplex_on_pty() {
        let run = Run::parse("duplex", "5333333", Some("10240")).unwrap();
        let (mut peer, port) = pair(run.baud);
        std::thread::scope(|scope| {
            let host = scope.spawn(|| transfer(port, run, false).unwrap());
            let mut checker = Receiver::new(Source::Host, run.frames);
            let mut bytes = [0; SIZE];
            for seq in 0..run.frames {
                peer.read_exact(&mut bytes).unwrap();
                checker.feed(&bytes);
                encode(&mut bytes, Source::Nordic, seq);
                peer.write_all(&bytes).unwrap();
            }
            assert!(checker.finish().clean());
            host.join().unwrap();
        });
    }

    #[test]
    fn timing_check_and_truncated_run() {
        let run = Run::parse("timing", "4000000", Some("1")).unwrap();
        let (mut peer, port) = pair(run.baud);
        peer.write_all(&[0x55; SIZE]).unwrap();
        transfer(port, run, false).unwrap();
        let run = Run::parse("tx", "1000000", Some("2")).unwrap();
        let (mut peer, port) = pair(run.baud);
        let mut bytes = [0; SIZE];
        encode(&mut bytes, Source::Nordic, 0);
        peer.write_all(&bytes).unwrap();
        assert!(transfer(port, run, false).is_err());
    }
}
