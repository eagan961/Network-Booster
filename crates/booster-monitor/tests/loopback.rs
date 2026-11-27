//! Run inside a disposable network namespace with its loopback link up.
use booster_monitor::Monitor;
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process,
};

#[test]
#[ignore = "requires Linux socket diagnostics and an enabled loopback link"]
fn payload_is_attributed_to_own_pid_without_capture() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut sender = TcpStream::connect(server.local_addr().unwrap()).unwrap();
    let (mut receiver, _) = server.accept().unwrap();
    let mut monitor = Monitor::default();
    let first = monitor.sample(Some("lo"));
    let app = first
        .apps
        .iter()
        .find(|a| a.pids.contains(&process::id()))
        .unwrap();
    let src = sender.local_addr().unwrap();
    let dst = sender.peer_addr().unwrap();
    assert!(
        app.flows
            .iter()
            .any(|f| f.src == src && f.dst == dst && !f.udp && f.cookie != 0),
        "{:?}",
        first.warnings
    );
    assert!(app.rx_bps.is_none());
    let body = [0x32u8; 4096];
    sender.write_all(&body).unwrap();
    let mut received = [0; 4096];
    receiver.read_exact(&mut received).unwrap();
    let sampled = monitor.sample(Some("lo"));
    let app = sampled
        .apps
        .iter()
        .find(|a| a.pids.contains(&process::id()))
        .unwrap();
    assert!(
        app.rx_bps.unwrap() > 0 && app.tx_bps.unwrap() > 0 && app.packets_ps.unwrap() > 0.0,
        "{app:?}"
    );
    assert!(sampled.rx_bps > 0 && sampled.tx_bps > 0 && sampled.rtt_ms.is_some());
}
