use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;

#[cfg(target_os = "linux")]
#[test]
fn cpfp_cli_confirmation_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let status = Command::new("python3")
        .args(["-I", "-S", "-B"])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/cpfp_receipt.py"
        ))
        .arg(env!("CARGO_BIN_EXE_vtorrent-cli"))
        .current_dir(dir.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .status()
        .expect("Python 3 is required for the Linux CLI terminal test");
    assert!(status.success(), "CPFP terminal fixture failed: {status}");
}

#[test]
fn cpfp_cli_discloses_confirmed_coin_and_total() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let extra = "ab".repeat(32);
    let response = serde_json::json!({
        "input_sats":1000,"total_input_sats":9546,"fee_sats":9000,"return_sats":546,
        "confirmed_input":{"txid":extra,"vout":3,"value_sats":8546},"address":"Vfixture",
        "parent_fee_sats":1000,"parent_bytes":200,"parent_signals_rbf":false,
        "quote_id":"cd".repeat(16),"max_child_bytes":500,"estimated_package_sat_per_byte":14.28,
        "warning":"The extra coin remains reserved."
    })
    .to_string();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.starts_with("POST /api/v1/wallet/cpfp/quote "));
        loop {
            line.clear();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
        }
        let request: serde_json::Value = serde_json::Deserializer::from_reader(reader)
            .into_iter()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(request["allow_confirmed_input"], true);
        write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", response.len(), response).unwrap();
    });
    let result = Command::new(env!("CARGO_BIN_EXE_vtorrent-cli"))
        .env_remove("VTORRENT_RPC_API_KEY")
        .env("NO_PROXY", "127.0.0.1")
        .args([
            "--rpc-url",
            &url,
            "accelerate",
            &"ef".repeat(32),
            "0",
            "--fee-sats",
            "9000",
            "--allow-confirmed-input",
        ])
        .output()
        .unwrap();
    assert!(result.status.success());
    server.join().unwrap();
    let text = String::from_utf8(result.stdout).unwrap();
    assert!(text.contains(&format!("{extra}:3")));
    assert!(text.contains("8546 sats") && text.contains("pending output: 1000 sats"));
    assert!(text.contains("Spend 9546 sats, pay 9000 sats in fees, return 546 sats"));
}
