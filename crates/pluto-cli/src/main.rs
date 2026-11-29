//! The external `pluto` command (Stage 21, M9 stage 6): a thin
//! client over the Unix socket a running Pluto listens on
//! (`~/.pluto/pluto.sock`). It parses with the same clap parser
//! the in-app terminal uses (`pluto_cli_core`), sends one
//! JSON-lines request, and prints the browser's answer.
//!
//! Usage: `pluto <command> [args...]` — see `pluto help`. When
//! no Pluto is running the socket is absent and this exits 1
//! saying so; it never starts a browser itself.

use clap::Parser as _;
use pluto_cli_core::{Cli, CliRequest, CliResponse, cli_socket_path};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

fn main() {
    let cli = Cli::parse();
    let Some(path) = cli_socket_path() else {
        eprintln!("pluto: no HOME — cannot find the socket");
        std::process::exit(1);
    };
    let mut stream = match UnixStream::connect(&path) {
        Ok(stream) => stream,
        Err(e) => {
            eprintln!(
                "pluto: no Pluto is running (cannot connect to {}: {e})",
                path.display()
            );
            std::process::exit(1);
        }
    };
    if let Err(e) = stream.set_read_timeout(Some(std::time::Duration::from_secs(10))) {
        eprintln!("pluto: cannot set a read timeout ({e})");
        std::process::exit(1);
    }
    let request = CliRequest {
        id: 1,
        command: cli.command,
    };
    if let Err(e) = stream.write_all(request.to_line().as_bytes()) {
        eprintln!("pluto: cannot send the command ({e})");
        std::process::exit(1);
    }
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => {
            eprintln!("pluto: the browser closed the connection without answering");
            std::process::exit(1);
        }
        Ok(_) => match serde_json::from_str::<CliResponse>(line.trim()) {
            Ok(response) => {
                if response.ok {
                    print!("{}", response.output);
                    if !response.output.ends_with('\n') {
                        println!();
                    }
                } else {
                    eprint!("{}", response.output);
                    if !response.output.ends_with('\n') {
                        eprintln!();
                    }
                    std::process::exit(1);
                }
            }
            Err(e) => {
                eprintln!("pluto: the browser answered something unreadable ({e})");
                std::process::exit(1);
            }
        },
        Err(e) => {
            eprintln!("pluto: cannot read the browser's answer ({e})");
            std::process::exit(1);
        }
    }
}
