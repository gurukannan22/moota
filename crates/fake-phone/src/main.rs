//! Runs a standalone invented Android phone on 127.0.0.1 for looking at the app's screens.
//!
//! This crate is for tests and looking at the screens only; it is never shipped.
//! `unwrap` and `expect` are allowed throughout this crate.

use fake_phone::{FakePhone, INTERNAL_ROOT};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::ExitCode;
use std::time::Duration;

const DEFAULT_PORT: u16 = 5038;
const BASE_TIME: u64 = 1_700_000_000;

fn main() -> ExitCode {
    let (port, slow) = match parse_args(std::env::args().skip(1)) {
        Ok(parsed) => parsed,
        Err(msg) => {
            eprintln!("{msg}");
            eprintln!("Usage: fake-phone [--port N] [--slow]");
            return ExitCode::FAILURE;
        }
    };
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let mut phone = match FakePhone::start_with(addr, "DEMO0001", "Demo Phone") {
        Ok(phone) => phone,
        Err(err) => {
            eprintln!("Could not listen on {addr}: {err}");
            return ExitCode::FAILURE;
        }
    };
    populate_demo_phone(&phone);
    if slow {
        // 200 small files * 300 ms each takes about one minute to copy.
        phone.set_slow_chunk_delay(Some(Duration::from_millis(300)));
    }
    println!(
        "Listening on {} ({}, {}).",
        phone.addr(),
        phone.model(),
        phone.serial()
    );
    println!(
        "Use it with: moota-cli --server {} backup <folder>",
        phone.addr()
    );
    phone.wait();
    ExitCode::SUCCESS
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<(u16, bool), String> {
    let mut port = DEFAULT_PORT;
    let mut slow = false;
    while let Some(arg) = args.next() {
        if arg == "--slow" {
            slow = true;
        } else if arg == "--port" {
            let value = args
                .next()
                .ok_or_else(|| "missing port number after --port".to_string())?;
            port = value
                .parse()
                .map_err(|_| format!("invalid port number: {value}"))?;
        } else if let Some(value) = arg.strip_prefix("--port=") {
            port = value
                .parse()
                .map_err(|_| format!("invalid port number: {value}"))?;
        } else {
            return Err(format!("unknown option: {arg}"));
        }
    }
    Ok((port, slow))
}

fn populate_demo_phone(phone: &FakePhone) {
    let mut index = 0u64;
    let mut add = |rel: &str, size: usize| {
        let path = format!("/storage/emulated/0/{rel}");
        let data = make_bytes(index, size);
        phone.put(path.as_bytes(), &data, BASE_TIME + index * 60);
        index += 1;
    };

    // 50 photos.
    let photo_exts = ["jpg", "heic", "png", "dng"];
    for i in 1..=50 {
        let ext = photo_exts[(i - 1) % photo_exts.len()];
        add(&format!("DCIM/Camera/IMG_{i:04}.{ext}"), 1_200 + i * 17);
    }
    // 20 videos.
    let video_exts = ["mp4", "mov", "mkv"];
    for i in 1..=20 {
        let ext = video_exts[(i - 1) % video_exts.len()];
        add(&format!("Movies/clip_{i:04}.{ext}"), 4_000 + i * 53);
    }
    // 30 music files.
    let music_exts = ["mp3", "flac", "m4a", "opus"];
    for i in 1..=30 {
        let ext = music_exts[(i - 1) % music_exts.len()];
        add(&format!("Music/track_{i:04}.{ext}"), 2_000 + i * 29);
    }
    // 35 documents (the first one is refused during copy).
    let doc_exts = ["pdf", "docx", "xlsx", "txt", "csv", "zip"];
    for i in 1..=35 {
        let ext = doc_exts[(i - 1) % doc_exts.len()];
        add(&format!("Documents/doc_{i:04}.{ext}"), 900 + i * 19);
    }
    // 45 chat files (WhatsApp and Telegram).
    for i in 1..=30 {
        add(
            &format!("Android/media/com.whatsapp/WhatsApp/Media/msg_{i:04}.jpg"),
            1_000 + i * 13,
        );
    }
    for i in 1..=15 {
        add(&format!("Telegram/file_{i:04}.mp4"), 2_500 + i * 31);
    }
    // 20 other files.
    for i in 1..=20 {
        add(&format!("Download/item_{i:04}.bin"), 700 + i * 11);
    }

    phone.set_find_status(
        INTERNAL_ROOT,
        1,
        b"find: /storage/emulated/0/Android/data: Permission denied\n",
    );
    phone.refuse_recv(
        b"/storage/emulated/0/Documents/doc_0001.pdf",
        "Permission denied",
    );
}

fn make_bytes(seed: u64, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (((i as u64).wrapping_mul(31).wrapping_add(seed * 17)) % 251) as u8)
        .collect()
}
