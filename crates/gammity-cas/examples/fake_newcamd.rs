//! Runs the in-process fake newcamd server of the tests as a standalone process, to try the
//! softcam pages of the dashboard without a card server. It understands only the test ECM
//! format (CAS-AD-11) and holds no real keys.
//!
//! ```text
//! cargo run -p gammity-cas --features test-util --example fake_newcamd -- \
//!     <port> <user> <password> <des_key 28 hex digits> [caid hex]
//! ```

use std::process::ExitCode;
use std::time::Duration;

use gammity_cas::newcamd::{CardData, CardProvider, parse_des_key};
use gammity_cas::testing::{FakeNewcamdConfig, FakeNewcamdServer};

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [port, user, password, des, rest @ ..] = args.as_slice() else {
        eprintln!("usage: fake_newcamd <port> <user> <password> <des_key> [caid hex]");
        return ExitCode::FAILURE;
    };
    let Ok(port) = port.parse::<u16>() else {
        eprintln!("bad port");
        return ExitCode::FAILURE;
    };
    let Some(des_key) = parse_des_key(des) else {
        eprintln!("des_key: 28 hex digits");
        return ExitCode::FAILURE;
    };
    let caid = rest
        .first()
        .and_then(|c| u16::from_str_radix(c.trim_start_matches("0x"), 16).ok())
        .unwrap_or(0x7F01);
    let cfg = FakeNewcamdConfig {
        user: user.clone(),
        password: password.clone(),
        des_key,
        card: CardData {
            caid,
            au: true,
            ua: [0, 0, 0, 0, 1, 2, 3, 4],
            providers: vec![CardProvider {
                ident: 0x0001,
                sa: [0; 8],
            }],
        },
        delay: Duration::from_millis(40),
    };
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let server = match FakeNewcamdServer::start_on(addr, cfg).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cannot listen on {addr}: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!("fake newcamd server on {}", server.addr());
    let _ = tokio::signal::ctrl_c().await;
    ExitCode::SUCCESS
}
