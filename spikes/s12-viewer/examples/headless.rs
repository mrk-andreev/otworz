//! Same reader and line counter as the viewer, without a window:
//!     cargo run --release --example headless -- FILE [SECS]
//! Prints the first-viewport read at 0/50/99 %, then line-count progress and memory.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use s12_viewer::reader::{self, Msg, Request};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = std::path::PathBuf::from(&args[1]);
    let secs: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(30);
    let (req_tx, req_rx) = mpsc::channel();
    let (msg_tx, msg_rx) = mpsc::channel();
    let t0 = Instant::now();
    reader::spawn(path, req_rx, move |m| {
        let _ = msg_tx.send(m);
    });
    let Ok(Msg::Opened {
        len,
        open_us,
        index,
    }) = msg_rx.recv()
    else {
        panic!("open failed")
    };
    println!("opened {len} bytes in {open_us} µs");
    for (g, pct) in [(1, 0), (2, 50), (3, 99)] {
        let t = Instant::now();
        req_tx
            .send(Request {
                generation: g,
                anchor: len / 100 * pct,
                delta: 0,
                visible: 44,
            })
            .unwrap();
        loop {
            match msg_rx.recv().unwrap() {
                Msg::Viewport(v) => {
                    println!(
                        "viewport at {pct:>2}%: {} rows, read {} µs, round trip {:.2} ms, first row {:?}",
                        v.rows.len(),
                        v.read_us,
                        t.elapsed().as_secs_f64() * 1e3,
                        v.rows
                            .first()
                            .map(|r| r.text.chars().take(40).collect::<String>())
                    );
                    break;
                }
                Msg::Failed(e) => panic!("{e}"),
                _ => {}
            }
        }
    }
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline && !index.done.load(Relaxed) {
        let _ = msg_rx.recv_timeout(Duration::from_millis(500));
    }
    let scanned = index.scanned.load(Relaxed);
    let scan_s = index.scan_ns.load(Relaxed) as f64 / 1e9;
    let (lines, exact) = index.line_count();
    println!(
        "after {:.1} s: counted {:.1} GB ({:.1}%) at {:.2} GB/s; lines {lines} ({}); index {:.1} MB",
        t0.elapsed().as_secs_f64(),
        scanned as f64 / 1e9,
        100. * scanned as f64 / len as f64,
        scanned as f64 / scan_s / 1e9,
        if exact { "exact" } else { "estimate" },
        index.memory_bytes() as f64 / 1e6,
    );
    // Line number at 50 % once the count has passed it (exact), via the checkpoints.
    if scanned >= len / 2 {
        req_tx
            .send(Request {
                generation: 9,
                anchor: len / 2,
                delta: 0,
                visible: 44,
            })
            .unwrap();
        while let Ok(m) = msg_rx.recv() {
            if let Msg::Viewport(v) = m {
                println!(
                    "line at 50%: {:?} (exact: {}), read {} µs",
                    v.rows[0].line, v.lines_exact, v.read_us
                );
                break;
            }
        }
    }
    let mut rusage: libc_rusage::Rusage = Default::default();
    libc_rusage::get(&mut rusage);
    println!("current RSS {:.1} MB", rusage.maxrss as f64 / 1e6);
}

mod libc_rusage {
    #[derive(Default)]
    pub struct Rusage {
        pub maxrss: u64,
    }
    pub fn get(r: &mut Rusage) {
        // `ps` avoids a libc dependency in this spike.
        let out = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        r.maxrss = out * 1024;
    }
}
