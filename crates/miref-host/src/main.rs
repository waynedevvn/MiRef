//! `miref-host --data <dir> --relay <url> [--images <dir>] [--role view|edit] [--approval]
//!            [--join <guest link>] [--name <name>] [--email <owner email>] [--title <board title>]
//!            [--keeper <node id>@<relay>] [--lan-only] [--certs-out <file>] [--home] [--account-dir <dir>] [--no-token] [--assume-supported]`
use anyhow::{Context, Result, bail};
use miref_host::{Host, Options, emit, parse_role};
use ref_core::access::Role;
use std::io::BufRead as _;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

const USAGE: &str = "usage: miref-host --data <dir> --relay <url> [--images <dir>] [--role view|edit] [--approval] \
[--join <guest link>] [--name <name>] [--email <owner email>] [--title <board title>] \
[--keeper <node id>@<relay>] [--lan-only] [--certs-out <file>] [--home] [--account-dir <dir>] [--no-token] [--assume-supported] [--no-small]";

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Options> {
    let (mut data, mut relay, mut images, mut join) = (None, None, None, None);
    let (mut role, mut approval) = (Role::Viewer, false);
    let (mut keeper, mut lan_only, mut certs_out) = (None, false, None);
    let (mut home, mut account_dir, mut no_token, mut assume_supported) = (false, None, false, false);
    let mut no_small = false;
    let (mut name, mut email, mut title) = (None, "host@miref.local".to_owned(), "MiRef host board".to_owned());
    while let Some(arg) = args.next() {
        let mut value = || args.next().with_context(|| format!("{arg} needs a value\n{USAGE}"));
        match arg.as_str() {
            "--data" => data = Some(PathBuf::from(value()?)),
            "--relay" => relay = Some(value()?),
            "--images" => images = Some(PathBuf::from(value()?)),
            "--role" => role = parse_role(&value()?)?,
            "--approval" => approval = true,
            "--join" => join = Some(value()?),
            "--name" => name = Some(value()?),
            "--email" => email = value()?,
            "--title" => title = value()?,
            "--keeper" => keeper = Some(value()?),
            "--lan-only" => lan_only = true,
            "--certs-out" => certs_out = Some(PathBuf::from(value()?)),
            "--home" => home = true,
            "--account-dir" => account_dir = Some(PathBuf::from(value()?)),
            "--no-token" => no_token = true,
            "--assume-supported" => assume_supported = true,
            "--no-small" => no_small = true,
            "-h" | "--help" => bail!("{USAGE}"),
            other => bail!("unknown argument {other:?}\n{USAGE}"),
        }
    }
    let name = name.unwrap_or_else(|| if join.is_some() { "Guest host" } else { "MiRef host" }.to_owned());
    Ok(Options {
        data: data.context(USAGE)?,
        relay: relay.context(USAGE)?,
        images,
        role,
        approval,
        join,
        name,
        email,
        title,
        keeper,
        lan_only,
        certs_out,
        home,
        account_dir,
        no_token,
        assume_supported,
        no_small,
    })
}

fn main() {
    if let Err(error) = run() {
        emit(serde_json::json!({ "type": "fatal", "message": format!("{error:#}") }));
        eprintln!("miref-host: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let opts = parse_args(std::env::args().skip(1))?;
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::Builder::new().name("miref-host-stdin".into()).spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    })?;
    let mut host = Host::start(opts)?;
    eprintln!("miref-host: node {}", host.node());
    loop {
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(line) => {
                if !host.command(&line) {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        host.pump();
    }
    host.shutdown();
    emit(serde_json::json!({ "type": "bye" }));
    Ok(())
}
