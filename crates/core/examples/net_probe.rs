//! For `scripts/test-net`: reads the network helper as the app does (`net::read`) and prints
//! the received and sent bytes of the cgroup at the given directory (`net::cgroup_id`).
//!   net_probe <socket> <cgroup directory>

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("net_probe: Linux only");
}

#[cfg(target_os = "linux")]
fn main() {
    use std::path::Path;

    use sebwatch_core::linux::net;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let [socket, dir] = &args[..] else {
        eprintln!("usage: net_probe <socket> <cgroup directory>");
        std::process::exit(2);
    };
    let counters = net::read(Path::new(socket)).unwrap_or_else(|e| {
        eprintln!("net_probe: {e}");
        std::process::exit(1);
    });
    let id = net::cgroup_id(Path::new(dir)).expect("the cgroup's directory");
    let (rx, tx) = counters.groups.get(&id).copied().unwrap_or_default();
    println!("{rx} {tx}");
}
