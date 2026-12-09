//! esp-emu-gui — native Rust GUI for esp-emu (Phase 1).
//!
//! A `winit` + `pixels` window showing the emulated MIPI-DSI display.
//! The GUI spawns the prebuilt `esp-emu` binary as a child process and
//! talks to it over `--cosim-tcp` (DSI frames, push) — the same
//! interface the Phase 0 spike proved. It does not touch the emulator
//! core. The GUI *is* the panel: it claims DSI virtual channel 0, so
//! do not run it against an emulator started with a `--cosim-board`
//! that also claims vc 0.
//!
//! Present model: the IO thread publishes completed frames into a
//! shared framebuffer and wakes the event loop; the GUI thread
//! presents only when a new frame is ready (`ControlFlow::Wait` +
//! 250 ms wakeups for the `--secs` timer and the fps title). A still
//! guest screen means no presents — no spin-loop CPU burn.
//!
//! Keys: `S` screenshot (PNG of the current frame), `Q` quit.
//! CLI: `--firmware <bin>` (required), `--esp-emu <path>`,
//! `--chip <esp32p4|esp32s3>`, `--cosim-tcp <addr>`,
//! `--secs <n>` (auto-quit after n seconds, for scripted runs),
//! `--screenshot <path>` (PNG written at exit), `--log <path>`
//! (emulator stdout/stderr).

mod cosim;
mod frame;

use crate::cosim::{run_cosim, CosimStats};
use crate::frame::SharedFrame;
use pixels::{Pixels, SurfaceTexture};
use std::fs::File;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::dpi::LogicalSize;
use winit::event::{ElementState, Event, KeyEvent, WindowEvent};
use winit::event_loop::{ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::Window;

fn write_png(frame: &frame::Frame, path: &str) -> std::io::Result<()> {
    let file = File::create(path)?;
    let mut encoder = png::Encoder::new(file, frame.width, frame.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&frame.rgba)?;
    writer.finish()?;
    Ok(())
}

fn screenshot(shared: &SharedFrame, path: &str) {
    let (f, _) = shared.get();
    match write_png(&f, path) {
        Ok(()) => println!("gui: screenshot {path} ({}x{})", f.width, f.height),
        Err(e) => eprintln!("gui: screenshot failed: {e}"),
    }
}

fn usage() -> ! {
    eprintln!("usage: esp-emu-gui --firmware <bin> [--esp-emu <path>] [--chip esp32p4] [--cosim-tcp 127.0.0.1:5597] [--secs N] [--screenshot <png>] [--log <file>]");
    std::process::exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut firmware = String::new();
    let mut esp_emu = "esp-emu".to_string();
    let mut chip = "esp32p4".to_string();
    let mut cosim_addr = "127.0.0.1:5597".to_string();
    let mut secs: u64 = 0;
    let mut screenshot_path = String::new();
    let mut log_path = "esp-emu-gui-emu.log".to_string();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--firmware" => {
                firmware = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            "--esp-emu" => {
                esp_emu = args.get(i + 1).cloned().unwrap_or(esp_emu);
                i += 2;
            }
            "--chip" => {
                chip = args.get(i + 1).cloned().unwrap_or(chip);
                i += 2;
            }
            "--cosim-tcp" => {
                cosim_addr = args.get(i + 1).cloned().unwrap_or(cosim_addr);
                i += 2;
            }
            "--secs" => {
                secs = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(0);
                i += 2;
            }
            "--screenshot" => {
                screenshot_path = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            "--log" => {
                log_path = args.get(i + 1).cloned().unwrap_or(log_path);
                i += 2;
            }
            _ => i += 1,
        }
    }
    if firmware.is_empty() || !std::path::Path::new(&firmware).exists() {
        eprintln!("gui: --firmware <bin> is required and must exist");
        usage();
    }

    let start = Instant::now();
    let run_deadline = if secs > 0 {
        Some(start + Duration::from_secs(secs))
    } else {
        None
    };

    // Spawn the emulator as a child; its stdout/stderr go to the log file.
    let log_file = match File::create(&log_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("gui: cannot create log file {log_path}: {e}");
            std::process::exit(1);
        }
    };
    let log_out = match log_file.try_clone() {
        Ok(f) => f,
        Err(e) => {
            eprintln!("gui: cannot clone log file: {e}");
            std::process::exit(1);
        }
    };
    println!("gui: spawning {esp_emu} --chip {chip} --firmware {firmware} --cosim-tcp {cosim_addr} --net user");
    println!("gui: emulator log: {log_path}");
    let mut child: Child = match Command::new(&esp_emu)
        .arg("--chip")
        .arg(&chip)
        .arg("--firmware")
        .arg(&firmware)
        .arg("--cosim-tcp")
        .arg(&cosim_addr)
        .arg("--net")
        .arg("user")
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_out))
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("gui: failed to spawn {esp_emu}: {e}");
            std::process::exit(1);
        }
    };

    let shared = Arc::new(SharedFrame::new(1280, 800));
    let stats = Arc::new(CosimStats::default());
    let stop = Arc::new(AtomicBool::new(false));

    let event_loop = match EventLoop::new() {
        Ok(el) => el,
        Err(e) => {
            eprintln!("gui: event loop: {e}");
            let _ = child.kill();
            std::process::exit(1);
        }
    };
    let proxy = event_loop.create_proxy();

    // IO thread: cosim-tcp DSI consumer -> shared framebuffer.
    let io_shared = shared.clone();
    let io_stats = stats.clone();
    let io_stop = stop.clone();
    let io_addr = cosim_addr.clone();
    let io_handle = std::thread::spawn(move || {
        run_cosim(&io_addr, io_shared, io_stop, io_stats, proxy);
    });

    let window = match event_loop.create_window(
        Window::default_attributes()
            .with_title("esp-emu-gui")
            .with_inner_size(LogicalSize::new(1280.0, 800.0)),
    ) {
        Ok(w) => Arc::new(w),
        Err(e) => {
            eprintln!("gui: window: {e}");
            stop.store(true, Ordering::SeqCst);
            let _ = child.kill();
            std::process::exit(1);
        }
    };
    let size = window.inner_size();
    let mut pixels = match Pixels::new(
        1280,
        800,
        SurfaceTexture::new(size.width, size.height, window.clone()),
    ) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("gui: pixels surface: {e}");
            stop.store(true, Ordering::SeqCst);
            let _ = child.kill();
            std::process::exit(1);
        }
    };
    let mut pixels_width: u32 = 1280;
    let mut pixels_height: u32 = 800;

    // NOTE: `presents` must be an Arc<AtomicU64>, not a plain u64:
    // the event-loop closure is `move`, and a plain u64 would be
    // copied into it — increments inside would never reach the
    // summary printed after `run` returns. (This exact trap shipped
    // in the first Phase 1 build, which reported 0 presents while
    // actually presenting.)
    let presents = Arc::new(AtomicU64::new(0));
    let presents_in = presents.clone();
    let mut last_presented_gen: u64 = u64::MAX;
    let user_events = Arc::new(AtomicU64::new(0));
    let redraws = Arc::new(AtomicU64::new(0));
    let user_events_in = user_events.clone();
    let redraws_in = redraws.clone();
    let mut last_title_update = Instant::now();
    let gui_stats = stats.clone();
    let fb_shared = shared.clone();
    let screenshot_path_clone = screenshot_path.clone();
    let shared_clone = shared.clone();

    println!("gui: window open, presenting on new frames only (S = screenshot, Q = quit)");
    let r = event_loop.run(move |event, elwt| {
        match event {
            Event::UserEvent(()) => {
                user_events_in.fetch_add(1, Ordering::Relaxed);
                window.request_redraw();
            }
            Event::WindowEvent {
                event: WindowEvent::RedrawRequested,
                ..
            } => {
                redraws_in.fetch_add(1, Ordering::Relaxed);
                let (f, gen) = shared_clone.get();
                if gen != last_presented_gen {
                    if f.width != pixels_width || f.height != pixels_height {
                        pixels.resize_buffer(f.width, f.height);
                        window.request_inner_size(LogicalSize::new(
                            f.width as f64,
                            f.height as f64,
                        ));
                        pixels_width = f.width;
                        pixels_height = f.height;
                    }
                    pixels.frame_mut().copy_from_slice(&f.rgba);
                    match pixels.render() {
                        Ok(()) => {
                            // Only content frames count toward the
                            // recalibrated exit (presents == received);
                            // blank startup/geometry frames are
                            // rendered but not counted.
                            if f.content {
                                presents_in.fetch_add(1, Ordering::Relaxed);
                            }
                            last_presented_gen = gen;
                        }
                        Err(e) => {
                            eprintln!("gui: render error: {e} (resizing surface)");
                            let s = window.inner_size();
                            let _ = pixels.resize_surface(s.width, s.height);
                        }
                    }
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(size),
                ..
            } => {
                if let Err(e) = pixels.resize_surface(size.width, size.height) {
                    eprintln!("gui: resize surface error: {e}");
                }
            }
            Event::WindowEvent {
                event:
                    WindowEvent::KeyboardInput {
                        event:
                            KeyEvent {
                                physical_key: PhysicalKey::Code(code),
                                state: ElementState::Pressed,
                                ..
                            },
                        ..
                    },
                ..
            } => match code {
                KeyCode::KeyQ => elwt.exit(),
                KeyCode::KeyS => {
                    let path = if screenshot_path_clone.is_empty() {
                        "esp-emu-gui-screenshot.png".to_string()
                    } else {
                        screenshot_path_clone.clone()
                    };
                    screenshot(&shared_clone, &path);
                }
                _ => {}
            },
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => elwt.exit(),
            Event::AboutToWait => {
                if let Some(d) = run_deadline {
                    if Instant::now() >= d {
                        elwt.exit();
                        return;
                    }
                }
                // Fallback wake path: if a frame arrived but no
                // UserEvent-driven redraw happened (e.g. proxy
                // delivery lost), request one here. The 250 ms
                // WaitUntil cadence bounds this to 4 checks/s.
                if fb_shared.generation() != last_presented_gen {
                    window.request_redraw();
                }
                if last_title_update.elapsed() >= Duration::from_secs(1) {
                    let el = start.elapsed().as_secs_f64();
                    let recv = gui_stats.frames.load(Ordering::Relaxed);
                    let fps = if el > 0.0 {
                        presents_in.load(Ordering::Relaxed) as f64 / el
                    } else {
                        0.0
                    };
                    window.set_title(&format!(
                        "esp-emu-gui — {fps:.2} fps — frame {recv} — {firmware}"
                    ));
                    last_title_update = Instant::now();
                }
                elwt.set_control_flow(ControlFlow::WaitUntil(
                    Instant::now() + Duration::from_millis(250),
                ));
            }
            _ => {}
        }
    });
    if let Err(e) = r {
        eprintln!("gui: event loop error: {e}");
    }

    // Shutdown: stop the IO thread, kill the emulator, report.
    stop.store(true, Ordering::SeqCst);
    let _ = io_handle.join();
    match child.try_wait() {
        Ok(Some(status)) => println!("gui: emulator exited: {status}"),
        _ => {
            let _ = child.kill();
            match child.wait() {
                Ok(status) => println!("gui: emulator killed: {status}"),
                Err(e) => eprintln!("gui: emulator wait error: {e}"),
            }
        }
    }
    if !screenshot_path.is_empty() {
        screenshot(&shared, &screenshot_path);
    }

    let el = start.elapsed().as_secs_f64();
    let recv = stats.frames.load(Ordering::Relaxed);
    let presents = presents.load(Ordering::Relaxed);
    let rows = stats.rows_events.load(Ordering::Relaxed);
    let bytes = stats.dsi_bytes.load(Ordering::Relaxed);
    println!("gui: SUMMARY t={el:.1}s");
    println!("gui:   frames received: {recv} ({:.2} fps over {el:.1}s)", recv as f64 / el);
    println!("gui:   frames presented: {presents}");
    println!(
        "gui:   presents == received: {}",
        if presents == recv { "yes" } else { "NO — GUI dropped or duplicated frames" }
    );
    println!("gui:   rows_events: {rows} dsi payload bytes: {bytes}");
    println!(
        "gui:   user_events: {} redraws_requested: {}",
        user_events.load(Ordering::Relaxed),
        redraws.load(Ordering::Relaxed)
    );
    if recv == 0 {
        eprintln!("gui: no DSI frames arrived — check the emulator log {log_path}");
        std::process::exit(2);
    }
}
