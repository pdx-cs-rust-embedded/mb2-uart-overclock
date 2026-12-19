//! One run per reset. Only this module operates UARTE1.
use core::sync::atomic::{compiler_fence, Ordering::SeqCst};
use cortex_m_rt::entry;
use embedded_hal::digital::InputPin;
use microbit::{
    hal::{
        clocks::Clocks,
        gpio::{DriveConfig, Level},
        uarte, Timer,
    },
    pac, Board,
};
use nrf_pac::{
    shared::regs::Psel,
    uarte::{regs, vals::Enable},
    UARTE1 as UART,
};
use panic_rtt_target as _;
use rtt_target::{rprintln, rtt_init_print};
use static_cell::ConstStaticCell;
use uart_bench::{encode, Frame, Mode, Receiver, Run, Source, SIZE};

type Clock = Timer<pac::TIMER0>;

#[entry]
fn main() -> ! {
    rtt_init_print!();
    let run = Run::parse(
        option_env!("UART_MODE").unwrap_or("tx"),
        option_env!("UART_BAUD").unwrap_or("1000000"),
        option_env!("UART_FRAMES"),
    )
    .unwrap();
    let board = Board::take().unwrap();
    let _clocks = Clocks::new(board.CLOCK).enable_ext_hfosc();
    let route = option_env!("UART_PINS").unwrap_or("0,1");
    let (tx, rx) = if run.mode == Mode::Loopback {
        (board.edge.e02.degrade(), None)
    } else if route == "usb" {
        // The BSP owns the link to the interface MCU (P0.06 TX, P1.08 RX).
        let pins: uarte::Pins = board.uart.into();
        (
            pins.txd.into_disconnected(),
            Some(pins.rxd.into_pullup_input()),
        )
    } else {
        let (tx, rx) = match route {
            "0,1" => (board.edge.e00.degrade(), board.edge.e01.degrade()),
            "12,16" => (board.edge.e12.degrade(), board.edge.e16.degrade()),
            _ => panic!("UART_PINS must be 0,1, 12,16 or usb"),
        };
        (tx, Some(rx.into_pullup_input()))
    };
    let tx = tx.into_push_pull_output_drive(Level::High, DriveConfig::HighDrive0HighDrive1);
    // The loopback diagnostic samples its own TX on the unused P2 ring.
    let rx_psel = rx.as_ref().map_or(tx.psel_bits(), |pin| pin.psel_bits());
    configure(board.UARTE1, tx.psel_bits(), rx_psel, run);

    let mut timer = Timer::new(board.TIMER0);
    if matches!(run.mode, Mode::Tx | Mode::Timing) {
        if let Some(ms) = option_env!("UART_DELAY_MS") {
            let ms: u32 = ms.parse().unwrap();
            assert!((1..=60_000).contains(&ms));
            rprintln!("TX starts in {} ms", ms);
            timer.delay(ms * 1000);
        } else {
            rprintln!("Start host reader, then press A");
            let mut button = board.buttons.button_a;
            while button.is_high().unwrap() {}
        }
    }
    timer.start(u32::MAX);
    if transfer(&timer, run) {
        UART.enable().write(|w| w.set_enable(Enable::Disabled));
        rprintln!("Done. Reset for another run.");
    } else {
        // A stuck DMA task may still own its static buffers.
        rprintln!("Transfer aborted. Reset before retrying.");
    }
    loop {
        cortex_m::asm::wfi();
    }
}

/// Consume the BSP's singleton. The HAL's enum ends at 1 Mbaud.
/// nrf-pac accepts the full word without constructing an invalid enum.
/// This is a cold start, never a live reconfiguration.
fn configure(_port: pac::UARTE1, tx: u32, rx: u32, run: Run) {
    assert_eq!(UART.enable().read().enable(), Enable::Disabled);
    UART.psel().txd().write_value(Psel(tx));
    UART.psel().rxd().write_value(Psel(rx));
    UART.config().write_value(regs::Config(0)); // 8N1, no HWFC
    UART.baudrate().write_value(regs::Baudrate(run.register));
    UART.enable().write(|w| w.set_enable(Enable::Enabled));
    let actual = UART.baudrate().read().0;
    rprintln!(
        "{:?} baud={} BAUDRATE={:#010x} frames={} HFXO tx_psel={} rx_psel={}",
        run.mode,
        run.baud,
        actual,
        run.frames,
        tx,
        rx
    );
    assert_eq!(actual, run.register);
}

fn wait(timer: &Clock, event: &str, ready: impl Fn() -> bool) -> bool {
    let start = timer.read();
    while !ready() {
        if timer.read().wrapping_sub(start) >= 100_000 {
            rprintln!("Timed out waiting for {}", event);
            return false;
        }
    }
    true
}

#[derive(Default, Debug, PartialEq)]
struct Errors {
    framing: u32,
    parity: u32,
    breaks: u32,
    overrun: u32,
    timeout: u32,
    missed_buffer: u32,
}

impl Errors {
    fn collect(&mut self) {
        if UART.events_error().read() != 0 {
            UART.events_error().write_value(0);
            let flags = UART.errorsrc().read();
            UART.errorsrc().write_value(flags);
            self.framing += u32::from(flags.framing());
            self.parity += u32::from(flags.parity());
            self.breaks += u32::from(flags.break_());
            self.overrun += u32::from(flags.overrun());
        }
    }
}

fn start_tx(frame: &Frame) {
    UART.dma().tx().ptr().write_value(frame.as_ptr() as u32);
    compiler_fence(SeqCst);
    UART.tasks_dma().tx().start().write_value(1);
}

fn queue_rx(frame: &mut Frame) {
    compiler_fence(SeqCst);
    UART.dma().rx().ptr().write_value(frame.as_mut_ptr() as u32);
}

fn stop_rx(timer: &Clock) -> bool {
    UART.shorts().write(|w| w.set_endrx_startrx(false));
    UART.tasks_dma().rx().stop().write_value(1);
    wait(timer, "RXTO", || UART.events_rxto().read() != 0)
}

fn read_tail(timer: &Clock, active: &mut Frame, receiver: &mut Receiver) -> bool {
    let amount = UART.dma().rx().amount().read().amount() as usize;
    receiver.feed(&active[..amount]);

    // STOPRX may leave up to four bytes in the FIFO. Reuse the
    // consumed buffer only after RXTO, then wait for a fresh ENDRX.
    UART.events_dma().rx().end().write_value(0);
    queue_rx(active);
    UART.tasks_flushrx().write_value(1);
    if !wait(timer, "ENDRX after FLUSHRX", || {
        UART.events_dma().rx().end().read() != 0
    }) {
        return false;
    }
    let amount = UART.dma().rx().amount().read().amount() as usize;
    compiler_fence(SeqCst);
    receiver.feed(&active[..amount]);
    true
}

/// Return whether the peripheral has stopped and can be disabled.
fn transfer(timer: &Clock, run: Run) -> bool {
    let loopback = run.mode == Mode::Loopback;
    let receiving = matches!(run.mode, Mode::Rx | Mode::Duplex | Mode::Loopback);
    let sending = run.mode != Mode::Rx;
    let expected = if loopback {
        Source::Nordic
    } else {
        Source::Host
    };
    let mut receiver = Receiver::new(expected, run.frames);
    let mut errors = Errors::default();
    static RX: ConstStaticCell<[Frame; 2]> = ConstStaticCell::new([[0; SIZE]; 2]);
    static TX: ConstStaticCell<[Frame; 2]> = ConstStaticCell::new([[0x55; SIZE]; 2]);
    let rx = RX.take();
    let tx = TX.take();
    let mut active = 0;
    let mut sent = 0;
    let mut tx_us = 0;
    let mut rx_us = 0;
    let rx_events = UART.events_dma().rx();
    let tx_end = UART.events_dma().tx().end();
    if sending {
        UART.dma()
            .tx()
            .maxcnt()
            .write(|w| w.set_maxcnt(SIZE as u16));
        if run.mode != Mode::Timing {
            encode(&mut tx[0], Source::Nordic, 0);
        }
    }
    if receiving {
        UART.dma()
            .rx()
            .maxcnt()
            .write(|w| w.set_maxcnt(SIZE as u16));
        UART.shorts().write(|w| w.set_endrx_startrx(true));
        queue_rx(&mut rx[0]);
        UART.tasks_dma().rx().start().write_value(1);
        if !wait(timer, "initial RXSTARTED", || rx_events.ready().read() != 0) {
            errors.timeout += 1;
            rprintln!("RX {} clean=false", receiver.finish());
            rprintln!("{:?}", errors);
            return false;
        }
        rx_events.ready().write_value(0);
        queue_rx(&mut rx[1]);
    }
    if receiving && !loopback {
        let seconds = if option_env!("UART_AUTO").is_some() {
            4
        } else {
            60
        };
        rprintln!("RX armed. Start host within {} s.", seconds);
        let armed = timer.read();
        while UART.events_rxdrdy().read() == 0 && UART.events_error().read() == 0 {
            if timer.read().wrapping_sub(armed) >= seconds * 1_000_000 {
                errors.timeout += 1;
                break;
            }
        }
    }

    let start = timer.read();
    let limit = run.limit_us();
    let started_tx = sending && errors.timeout == 0;
    if started_tx {
        start_tx(&tx[0]);
        if run.mode != Mode::Timing && run.frames > 1 {
            encode(&mut tx[1], Source::Nordic, 1);
        }
    }
    while errors.timeout == 0 {
        let now = timer.read().wrapping_sub(start);
        if now >= limit {
            errors.timeout += 1;
            break;
        }
        if receiving {
            errors.collect();
            if UART.events_rxdrdy().read() != 0 {
                UART.events_rxdrdy().write_value(0);
                rx_us = now;
            }
            if rx_events.end().read() != 0 {
                rx_events.end().write_value(0);
                if !wait(timer, "next RXSTARTED", || rx_events.ready().read() != 0) {
                    errors.timeout += 1;
                    break;
                }
                rx_events.ready().write_value(0);
                compiler_fence(SeqCst);
                receiver.feed(&rx[active]);
                // ENDRX_STARTRX has switched to the other buffer. Only
                // offer this one again after the CPU has finished reading.
                queue_rx(&mut rx[active]);
                active ^= 1;
                if rx_events.end().read() != 0 {
                    errors.missed_buffer += 1;
                    break;
                }
            }
        }
        if sending && sent < run.frames && tx_end.read() != 0 {
            tx_end.write_value(0);
            compiler_fence(SeqCst);
            assert_eq!(UART.dma().tx().amount().read().amount() as usize, SIZE);
            sent += 1;
            tx_us = now;
            if sent < run.frames {
                let index = sent as usize % 2;
                start_tx(&tx[index]);
                if run.mode != Mode::Timing && sent + 1 < run.frames {
                    encode(&mut tx[index ^ 1], Source::Nordic, sent + 1);
                }
            }
        }
        if (!sending || sent == run.frames) && (!receiving || now - rx_us >= 500_000) {
            break;
        }
    }

    let mut stopped = true;
    if started_tx {
        UART.tasks_dma().tx().stop().write_value(1);
        if !wait(timer, "TXSTOPPED", || UART.events_txstopped().read() != 0) {
            errors.timeout += 1;
            stopped = false;
        }
    }
    if receiving {
        let rx_stopped = stop_rx(timer);
        compiler_fence(SeqCst);
        if !rx_stopped || !read_tail(timer, &mut rx[active], &mut receiver) {
            errors.timeout += 1;
            stopped = false;
        }
        errors.collect();
        let stats = receiver.finish();
        if stats.wire_bytes < u64::from(run.wire_bytes())
            && errors.timeout == 0
            && errors.missed_buffer == 0
        {
            errors.timeout += 1;
        }
        rprintln!(
            "RX {} elapsed_us={} useful_B/s={} clean={}",
            stats,
            rx_us,
            stats.bytes_per_second(rx_us.into()),
            stats.clean() && errors == Errors::default()
        );
    }
    if sending {
        rprintln!(
            "TX blocks={}/{} wire_bytes={} elapsed_us={}",
            sent,
            run.frames,
            sent * SIZE as u32,
            tx_us
        );
    }
    rprintln!("{:?}", errors);
    stopped
}
