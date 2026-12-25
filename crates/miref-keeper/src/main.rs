//! `miref-keeper` CLI:
//!   miref-keeper serve --data <dir> --key <file> [--relay <url>] [--bind-udp <port>]
//!                      [--founders <file>] [--limits <file>] [--metrics 127.0.0.1:9091]
//!                      [--accounts off|required] [--client-id <id>[,<id>...]] [--account-key <file>]
//!                      [--certs <file>] [--r2 <file>]
//!   miref-keeper ls --data <dir>
//!   miref-keeper rm <keep id> --data <dir>
//!   miref-keeper ban <keep id or node id> --data <dir>
//!   miref-keeper unban <keep id or node id> --data <dir>

use anyhow::{Context, Result, bail};
use miref_keeper::account::{AccountConfig, parse_client_ids};
use miref_keeper::admin::{self, BanTarget};
use miref_keeper::blob_r2::R2Config;
use miref_keeper::limits::{AccountsMode, Founders, Limits};
use miref_keeper::server::{KeeperServer, ServerConfig};
use ref_keep::encode_hex;
use std::fs;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;

const USAGE: &str = "\
usage:
  miref-keeper serve --data <dir> --key <file> [--relay <url>] [--bind-udp <port>] [--founders <file>] [--limits <file>] [--metrics <addr>] [--web-blobs <addr> --web-blobs-url <https url>] [--accounts off|required] [--client-id <id>[,<id>...]] [--account-key <file>] [--certs <file>] [--r2 <file>]
  miref-keeper ls --data <dir>
  miref-keeper rm <keep id> --data <dir>
  miref-keeper ban <keep id or node id> --data <dir>
  miref-keeper unban <keep id or node id> --data <dir>";

enum Cmd {
    Serve(ServeArgs),
    Ls { data: PathBuf },
    Rm { data: PathBuf, keep_id: [u8; 16] },
    Ban { data: PathBuf, target: BanTarget },
    Unban { data: PathBuf, target: BanTarget },
}

struct ServeArgs {
    data: PathBuf,
    key: PathBuf,
    relay: Option<String>,
    bind_udp: Option<u16>,
    founders: Option<PathBuf>,
    limits: Option<PathBuf>,
    metrics: Option<SocketAddr>,
    web_blobs: Option<(SocketAddr, String)>,
    accounts: Option<AccountsMode>,
    client_ids: Vec<String>,
    account_key: Option<PathBuf>,
    certs: Option<PathBuf>,
    r2: Option<PathBuf>,
}

fn main() {
    if let Err(err) = run() {
        eprintln!("miref-keeper: {err:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cmd = parse_args(std::env::args().skip(1))?;
    match cmd {
        Cmd::Serve(args) => run_serve(args),
        Cmd::Ls { data } => {
            let rows = admin::list_boards(&data)?;
            print!("{}", admin::format_board_list(&rows));
            Ok(())
        }
        Cmd::Rm { data, keep_id } => {
            if admin::remove_board(&data, &keep_id)? {
                println!("removed {}", encode_hex(&keep_id));
                Ok(())
            } else {
                bail!("board {} not found", encode_hex(&keep_id));
            }
        }
        Cmd::Ban { data, target } => {
            let added = admin::ban(&data, target)?;
            println!("{} {}", if added { "banned" } else { "already banned" }, format_target(target));
            Ok(())
        }
        Cmd::Unban { data, target } => {
            let removed = admin::unban(&data, target)?;
            println!("{} {}", if removed { "unbanned" } else { "not banned" }, format_target(target));
            Ok(())
        }
    }
}

fn run_serve(args: ServeArgs) -> Result<()> {
    let mut limits = if let Some(path) = &args.limits {
        let raw = fs::read(path).with_context(|| format!("reading limits file {}", path.display()))?;
        serde_json::from_slice::<Limits>(&raw)
            .with_context(|| format!("parsing limits JSON {}", path.display()))?
    } else {
        Limits::default()
    };
    if let Some(path) = &args.founders {
        limits.founders = Some(Founders::load_file(path)?);
    }
    if let Some(mode) = args.accounts {
        limits.accounts = mode;
    }

    let account = match limits.accounts {
        AccountsMode::Off => None,
        AccountsMode::Required => {
            if args.client_ids.is_empty() {
                bail!("--client-id is required when --accounts required\n{USAGE}");
            }
            let account_key_path = args
                .account_key
                .unwrap_or_else(|| args.data.join("account.key"));
            Some(AccountConfig {
                client_id: args.client_ids.join(","),
                account_key_path,
                certs_path: args.certs,
            })
        }
    };

    let r2 = args
        .r2
        .as_deref()
        .map(R2Config::load_file)
        .transpose()?;

    let cfg = ServerConfig {
        data_dir: args.data,
        key_path: args.key,
        relay_url: args.relay,
        bind_udp: args.bind_udp,
        limits,
        metrics_addr: args.metrics,
        web_blobs: args.web_blobs,
        account,
        r2,
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("building tokio runtime")?;

    rt.block_on(async move {
        let server = KeeperServer::start(cfg).await?;
        let node_id = server.endpoint_id();
        println!("{node_id}");
        println!("{}", server.addr_str());
        let _ = std::io::stdout().flush();

        if let Some(m) = server.metrics_addr() {
            eprintln!("miref-keeper: metrics listening on http://{m}/metrics");
        }
        if let Some(port) = server.bound_udp_port() {
            eprintln!("miref-keeper: listening udp :{port}, node {}", &node_id.to_string()[..8]);
        }

        wait_for_shutdown_signal().await;
        eprintln!("miref-keeper: shutting down");
        server.shutdown().await;
        Ok(())
    })
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(s) = &mut sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn format_target(t: BanTarget) -> String {
    match t {
        BanTarget::Board(id) => format!("board {}", encode_hex(&id)),
        BanTarget::Node(id) => format!("node {}", encode_hex(&id)),
    }
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Cmd> {
    let mut raw: Vec<String> = args.collect();
    if raw.is_empty() {
        bail!("{USAGE}");
    }

    // Allow `--data <dir>` before or after the subcommand for ergonomic ops use.
    let mut pre_data: Option<PathBuf> = None;
    let idx = 0;
    while idx < raw.len() {
        match raw[idx].as_str() {
            "-h" | "--help" => bail!("{USAGE}"),
            "--data" => {
                if idx + 1 >= raw.len() {
                    bail!("--data needs a value\n{USAGE}");
                }
                pre_data = Some(PathBuf::from(raw[idx + 1].clone()));
                raw.drain(idx..=idx + 1);
            }
            _ => break,
        }
    }

    if raw.is_empty() {
        bail!("{USAGE}");
    }
    let sub = raw.remove(0);
    let mut iter = raw.into_iter();

    match sub.as_str() {
        "serve" => {
            let mut data = pre_data;
            let mut key = None;
            let mut relay = None;
            let mut bind_udp = None;
            let mut founders = None;
            let mut limits = None;
            let mut metrics = None;
            let (mut web_blobs, mut web_blobs_url) = (None, None);
            let mut accounts = None;
            let mut client_ids = Vec::new();
            let mut account_key = None;
            let mut certs = None;
            let mut r2 = None;
            while let Some(arg) = iter.next() {
                let mut val = || iter.next().with_context(|| format!("{arg} needs a value\n{USAGE}"));
                match arg.as_str() {
                    "--data" => data = Some(PathBuf::from(val()?)),
                    "--key" => key = Some(PathBuf::from(val()?)),
                    "--relay" => {
                        let v = val()?;
                        if v != "none" && !v.is_empty() {
                            relay = Some(v);
                        }
                    }
                    "--bind-udp" => {
                        let s = val()?;
                        bind_udp = Some(s.parse::<u16>().with_context(|| format!("bad --bind-udp {s:?}"))?);
                    }
                    "--founders" => founders = Some(PathBuf::from(val()?)),
                    "--limits" => limits = Some(PathBuf::from(val()?)),
                    "--web-blobs" => {
                        let s = val()?;
                        web_blobs = Some(s.parse::<SocketAddr>().with_context(|| format!("bad --web-blobs {s:?}"))?);
                    }
                    "--web-blobs-url" => web_blobs_url = Some(val()?),
                    "--metrics" => {
                        let s = val()?;
                        metrics = Some(s.parse::<SocketAddr>().with_context(|| format!("bad --metrics {s:?}"))?);
                    }
                    "--accounts" => {
                        let s = val()?;
                        accounts = Some(match s.as_str() {
                            "off" => AccountsMode::Off,
                            "required" => AccountsMode::Required,
                            _ => bail!("bad --accounts {s:?} (expected off or required)\n{USAGE}"),
                        });
                    }
                    "--client-id" => {
                        for id in parse_client_ids(&val()?) {
                            if !client_ids.contains(&id) {
                                client_ids.push(id);
                            }
                        }
                    }
                    "--account-key" => account_key = Some(PathBuf::from(val()?)),
                    "--certs" => certs = Some(PathBuf::from(val()?)),
                    "--r2" => r2 = Some(PathBuf::from(val()?)),
                    "-h" | "--help" => bail!("{USAGE}"),
                    other => bail!("unknown argument {other:?}\n{USAGE}"),
                }
            }
            Ok(Cmd::Serve(ServeArgs {
                data: data.with_context(|| format!("--data is required\n{USAGE}"))?,
                key: key.with_context(|| format!("--key is required\n{USAGE}"))?,
                relay,
                bind_udp,
                founders,
                limits,
                metrics,
                web_blobs: match (web_blobs, web_blobs_url) {
                    (Some(addr), Some(url)) => Some((addr, url)),
                    (None, None) => None,
                    _ => bail!("--web-blobs and --web-blobs-url go together\n{USAGE}"),
                },
                accounts,
                client_ids,
                account_key,
                certs,
                r2,
            }))
        }
        "ls" => {
            let (data, pos) = parse_admin_flags(pre_data, iter)?;
            if !pos.is_empty() {
                bail!("unexpected argument {:?}\n{USAGE}", pos[0]);
            }
            Ok(Cmd::Ls { data })
        }
        "rm" => {
            let (data, pos) = parse_admin_flags(pre_data, iter)?;
            if pos.len() != 1 {
                bail!("rm expects exactly one <keep id>\n{USAGE}");
            }
            Ok(Cmd::Rm { data, keep_id: admin::parse_keep_id(&pos[0])? })
        }
        "ban" => {
            let (data, pos) = parse_admin_flags(pre_data, iter)?;
            if pos.len() != 1 {
                bail!("ban expects exactly one <keep id or node id>\n{USAGE}");
            }
            Ok(Cmd::Ban { data, target: admin::parse_ban_target(&pos[0])? })
        }
        "unban" => {
            let (data, pos) = parse_admin_flags(pre_data, iter)?;
            if pos.len() != 1 {
                bail!("unban expects exactly one <keep id or node id>\n{USAGE}");
            }
            Ok(Cmd::Unban { data, target: admin::parse_ban_target(&pos[0])? })
        }
        other => bail!("unknown subcommand {other:?}\n{USAGE}"),
    }
}

fn parse_admin_flags(
    mut data: Option<PathBuf>,
    mut iter: impl Iterator<Item = String>,
) -> Result<(PathBuf, Vec<String>)> {
    let mut pos = Vec::new();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--data" => {
                let v = iter.next().with_context(|| format!("--data needs a value\n{USAGE}"))?;
                data = Some(PathBuf::from(v));
            }
            "-h" | "--help" => bail!("{USAGE}"),
            other if other.starts_with('-') => bail!("unknown argument {other:?}\n{USAGE}"),
            other => pos.push(other.to_owned()),
        }
    }
    let data = data.with_context(|| format!("--data is required\n{USAGE}"))?;
    Ok((data, pos))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cmd> {
        parse_args(args.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn parse_serve_and_admin_subcommands() {
        let cmd = parse(&[
            "serve",
            "--data", "/tmp/d",
            "--key", "/tmp/node.key",
            "--relay", "https://relay.miref.e18.us:8443",
            "--bind-udp", "47182",
            "--founders", "/tmp/founders.txt",
            "--limits", "/tmp/limits.json",
            "--metrics", "127.0.0.1:9091",
        ])
        .unwrap();
        match cmd {
            Cmd::Serve(s) => {
                assert_eq!(s.data, PathBuf::from("/tmp/d"));
                assert_eq!(s.key, PathBuf::from("/tmp/node.key"));
                assert_eq!(s.relay.as_deref(), Some("https://relay.miref.e18.us:8443"));
                assert_eq!(s.bind_udp, Some(47182));
                assert_eq!(s.founders, Some(PathBuf::from("/tmp/founders.txt")));
                assert_eq!(s.limits, Some(PathBuf::from("/tmp/limits.json")));
                assert_eq!(s.metrics, Some("127.0.0.1:9091".parse().unwrap()));
            }
            _ => panic!("expected Serve"),
        }

        let keep_hex = "11".repeat(16);
        let node_hex = "22".repeat(32);
        assert!(matches!(parse(&["ls", "--data", "/tmp/d"]).unwrap(), Cmd::Ls { .. }));
        assert!(matches!(parse(&["--data", "/tmp/d", "ls"]).unwrap(), Cmd::Ls { .. }));
        assert!(matches!(parse(&["rm", &keep_hex, "--data", "/tmp/d"]).unwrap(), Cmd::Rm { .. }));
        assert!(matches!(
            parse(&["ban", &keep_hex, "--data", "/tmp/d"]).unwrap(),
            Cmd::Ban { target: BanTarget::Board(_), .. }
        ));
        assert!(matches!(
            parse(&["unban", &node_hex, "--data", "/tmp/d"]).unwrap(),
            Cmd::Unban { target: BanTarget::Node(_), .. }
        ));
    }

    #[test]
    fn parse_account_flags() {
        let cmd = parse(&[
            "serve",
            "--data", "/tmp/d",
            "--key", "/tmp/node.key",
            "--accounts", "required",
            "--client-id", "cid.apps.googleusercontent.com",
            "--account-key", "/tmp/account.key",
            "--certs", "/tmp/certs.json",
        ])
        .unwrap();
        match cmd {
            Cmd::Serve(s) => {
                assert_eq!(s.accounts, Some(AccountsMode::Required));
                assert_eq!(s.client_ids, vec!["cid.apps.googleusercontent.com"]);
                assert_eq!(s.account_key, Some(PathBuf::from("/tmp/account.key")));
                assert_eq!(s.certs, Some(PathBuf::from("/tmp/certs.json")));
                assert_eq!(s.r2, None);
            }
            _ => panic!("expected Serve"),
        }

        // Repeatable --client-id and comma-separated values both work and deduplicate in order.
        let multi = parse(&[
            "serve",
            "--data", "/tmp/d",
            "--key", "/tmp/node.key",
            "--accounts", "required",
            "--client-id", "new.apps.googleusercontent.com, legacy.apps.googleusercontent.com",
            "--client-id", "legacy.apps.googleusercontent.com",
            "--client-id", "extra.apps.googleusercontent.com",
        ])
        .unwrap();
        match multi {
            Cmd::Serve(s) => assert_eq!(
                s.client_ids,
                vec![
                    "new.apps.googleusercontent.com",
                    "legacy.apps.googleusercontent.com",
                    "extra.apps.googleusercontent.com",
                ]
            ),
            _ => panic!("expected Serve"),
        }

        let cmd_r2 = parse(&[
            "serve",
            "--data", "/tmp/d",
            "--key", "/tmp/node.key",
            "--r2", "/etc/miref-keeper/r2.json",
        ])
        .unwrap();
        match cmd_r2 {
            Cmd::Serve(s) => assert_eq!(s.r2, Some(PathBuf::from("/etc/miref-keeper/r2.json"))),
            _ => panic!("expected Serve"),
        }

        assert!(parse(&[
            "serve", "--data", "/tmp/d", "--key", "/tmp/node.key", "--accounts", "bogus"
        ]).is_err());
    }
}
