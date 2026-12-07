//! The guest network on a real Ubuntu sandbox. These use the real data
//! folder and the image built by `petri image build ubuntu`, and they reach
//! the internet. Run them with
//! `cargo test -p petribox-engine-qemu --test real_net -- --ignored --test-threads 1`.

use petribox_core::config::{Overrides, resolve};
use petribox_core::engine::Engine;
use petribox_core::os;
use petribox_core::paths::DataPaths;
use petribox_core::rundir::RunDir;
use petribox_core::spec::{GuestOs, NetworkMode};
use petribox_engine_qemu::args::Tuning;
use petribox_engine_qemu::locate;
use petribox_engine_qemu::vm::QemuEngine;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// A small public page, and 25 MB from a public speed-test service, which
/// refuses more than that in one request.
const PUBLIC_PAGE: &str = "https://example.com/";
const PART: &str = "https://speed.cloudflare.com/__down?bytes=25000000";

/// What the guest said about each URL: `Some(bytes per second)` when the
/// fetch worked, `None` when it failed.
fn fetch_in_guest(network: NetworkMode, urls: &[String]) -> Vec<(String, Option<f64>)> {
    let paths = DataPaths::resolve(&|k| std::env::var(k).ok()).unwrap();
    let engine = QemuEngine {
        install: locate::find(&paths).unwrap(),
        tuning: Tuning::default(),
        paths: paths.clone(),
    };
    let overrides = Overrides {
        headless: true,
        net: Some(network),
        ..Overrides::default()
    };
    let mut spec = resolve("ubuntu", &overrides, os::host_cpus()).unwrap();
    spec.selftest = Some(format!("net:{}", urls.join(",")));
    let run = RunDir::create(&paths).unwrap();
    let disk = run.path.join("disk.qcow2");
    engine
        .create_overlay(&paths.golden_disk(GuestOs::Ubuntu), &disk)
        .unwrap();
    let vm = engine.launch(&spec, &run, &disk).unwrap();
    let serial = run.path.join("serial.log");
    let deadline = Instant::now() + Duration::from_secs(240);
    let results = loop {
        let log = std::fs::read(&serial).unwrap_or_default();
        let results: Vec<_> = String::from_utf8_lossy(&log)
            .lines()
            .filter_map(|line| {
                // Kernel messages can share the line with the marker.
                let rest = &line[line.find("NETTEST ")? + "NETTEST ".len()..];
                let mut words = rest.split(' ');
                let url = words.next()?.to_string();
                let speed = match words.next()? {
                    "ok" => Some(words.next()?.parse().ok()?),
                    _ => None,
                };
                Some((url, speed))
            })
            .collect();
        if results.len() >= urls.len() {
            break results;
        }
        if Instant::now() >= deadline {
            let keep = std::env::temp_dir().join("petribox-real-net-serial.log");
            let _ = std::fs::copy(&serial, &keep);
            panic!("the guest reported {results:?}; serial log kept in the temp folder");
        }
        sleep(Duration::from_millis(500));
    };
    drop(vm);
    let _ = run.remove();
    results
}

/// An HTTP server on the host's loopback that counts the connections it gets.
fn loopback_server() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            counter.fetch_add(1, Ordering::SeqCst);
            let mut stream = stream;
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.read(&mut [0; 1024]);
            let _ = stream.write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\nok");
        }
    });
    (port, seen)
}

/// The host's own non-loopback IPv4 address, if it has one.
fn lan_address() -> Option<Ipv4Addr> {
    os::host_ipv4_networks()
        .into_iter()
        .map(|(ip, _)| ip)
        .find(|ip| !ip.is_loopback() && !ip.is_link_local())
}

#[test]
#[ignore = "needs QEMU, the ubuntu image and the internet"]
fn real_internet_reaches_a_public_https_page() {
    let mut urls = vec![PUBLIC_PAGE.to_string()];
    // Four parts make 100 MB; a query string tells them apart in the log.
    urls.extend((0..4).map(|n| format!("{PART}&part={n}")));
    let results = fetch_in_guest(NetworkMode::Internet, &urls);
    assert!(
        results.iter().all(|(_, speed)| speed.is_some()),
        "{results:?}"
    );
    let speeds: Vec<f64> = results[1..].iter().filter_map(|(_, s)| *s).collect();
    let mean = speeds.iter().sum::<f64>() / speeds.len() as f64;
    eprintln!(
        "100 MB download in 4 parts: {:.1} MB/s on average",
        mean / 1_000_000.0
    );
}

#[test]
#[ignore = "needs QEMU and the ubuntu image"]
fn real_internet_does_not_reach_host_loopback() {
    let (port, seen) = loopback_server();
    let mut urls = vec![
        format!("http://10.0.2.2:{port}/"),
        format!("http://127.0.0.1:{port}/"),
    ];
    if let Some(lan) = lan_address() {
        urls.push(format!("http://{lan}:{port}/"));
    }
    let results = fetch_in_guest(NetworkMode::Internet, &urls);
    for (url, speed) in &results {
        assert!(speed.is_none(), "the guest reached {url}");
    }
    assert_eq!(
        seen.load(Ordering::SeqCst),
        0,
        "the host server was never reached"
    );
}

#[test]
#[ignore = "needs QEMU and the ubuntu image"]
fn real_host_mode_reaches_loopback() {
    let (port, seen) = loopback_server();
    let results = fetch_in_guest(NetworkMode::Host, &[format!("http://10.0.2.2:{port}/")]);
    assert!(results[0].1.is_some(), "{results:?}");
    assert!(seen.load(Ordering::SeqCst) >= 1);
}
