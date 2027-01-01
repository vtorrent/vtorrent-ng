#[cfg(target_os = "linux")]
fn main() {
    use std::path::PathBuf;

    let path = std::env::args_os()
        .nth(1)
        .or_else(|| std::env::var_os("VTORRENT_E2E_COORDINATOR_CONFIG"))
        .map(PathBuf::from);
    let Some(path) = path else {
        eprintln!("usage: vtorrent-discovery-coordinator <private-config.json>");
        std::process::exit(2);
    };
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("discovery coordinator runtime failed: {error}");
            std::process::exit(1);
        }
    };
    if let Err(error) = runtime.block_on(vtorrent_rpc::discovery::coordinator::run(&path)) {
        eprintln!("discovery coordinator failed: {error}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("discovery coordinator requires Linux fixtures");
    std::process::exit(2);
}
