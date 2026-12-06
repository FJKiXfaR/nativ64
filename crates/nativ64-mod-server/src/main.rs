//! `nativ64-modserver`: runs a session without a window.
//!
//! The loop belongs to the library; this file only turns arguments into a `Config` and prints one
//! summary line a second, so an operator can tell a stalled session from a busy one.

use std::process::ExitCode;

use nativ64_mod_server::{Config, Server};

const USAGE: &str =
    "usage: nativ64-modserver [--bind ADDR] [--port N] [--tick-rate N] [--max-peers N]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let config = match parse(&args) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("nativ64-modserver: {e}");
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let mut server = match Server::bind(config) {
        Ok(server) => server,
        Err(e) => {
            eprintln!("nativ64-modserver: {e}");
            return ExitCode::from(1);
        }
    };
    match server.local_addr() {
        Some((ip, port)) => println!(
            "nativ64-modserver: listening on {ip}:{port} at {} Hz",
            server.tick_rate()
        ),
        None => println!("nativ64-modserver: running at {} Hz", server.tick_rate()),
    }
    server.run_reporting(|s| {
        println!(
            "nativ64-modserver: ticks {} peers {}",
            s.ticks(),
            s.peer_count()
        )
    });
}

fn parse(args: &[String]) -> Result<Config, String> {
    let mut config = Config::default();
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = match args[i].split_once('=') {
            Some((flag, value)) => (flag, Some(value.to_string())),
            None => (args[i].as_str(), None),
        };
        let value = match inline {
            Some(value) => value,
            None => {
                i += 1;
                args.get(i)
                    .cloned()
                    .ok_or_else(|| format!("{flag} needs a value"))?
            }
        };
        match flag {
            "--bind" => {
                config.bind = value
                    .parse()
                    .map_err(|_| format!("{value} is not an IPv4 address"))?
            }
            "--port" => {
                config.port = value
                    .parse()
                    .map_err(|_| format!("{value} is not a port"))?
            }
            "--tick-rate" => {
                config.tick_rate = value
                    .parse()
                    .map_err(|_| format!("{value} is not a tick rate"))?;
                if config.tick_rate == 0 {
                    return Err("the tick rate must be above zero".to_string());
                }
            }
            "--max-peers" => {
                config.max_peers = value
                    .parse()
                    .map_err(|_| format!("{value} is not a peer count"))?;
                if config.max_peers == 0 {
                    return Err("the peer limit must be above zero".to_string());
                }
            }
            other => return Err(format!("unknown option {other}")),
        }
        i += 1;
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn the_defaults_are_the_documented_ones() {
        let config = parse(&[]).expect("no arguments is valid");
        assert_eq!(config, Config::default());
        assert_eq!(config.bind, Ipv4Addr::UNSPECIFIED);
        assert_eq!(config.port, 7777);
    }

    #[test]
    fn every_flag_overrides_its_default_and_a_bad_value_is_refused() {
        let config = parse(&args(&[
            "--bind",
            "127.0.0.1",
            "--port",
            "9000",
            "--tick-rate=120",
            "--max-peers",
            "4",
        ]))
        .expect("parses");
        assert_eq!(config.bind, Ipv4Addr::LOCALHOST);
        assert_eq!(config.port, 9000);
        assert_eq!(config.tick_rate, 120);
        assert_eq!(config.max_peers, 4);

        assert!(parse(&args(&["--port", "http"])).is_err());
        assert!(parse(&args(&["--tick-rate", "0"])).is_err());
        assert!(parse(&args(&["--unknown", "1"])).is_err());
        assert!(parse(&args(&["--bind"])).is_err());
    }
}
