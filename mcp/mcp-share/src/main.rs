//! mcp-share: run one copy of a stdio MCP server and share it between many clients.
mod daemon;
mod proxy;
mod status;
mod util;

pub struct Opts {
    pub name: Option<String>,
    pub idle: u64,
    pub key_env: Vec<String>,
    pub key_cwd: bool,
    pub no_reconnect: bool,
    pub cmd: Vec<String>,
}

const USAGE: &str = "\
mcp-share - share one stdio MCP server between many clients

USAGE:
  mcp-share [OPTIONS] -- <server command> [args...]
  mcp-share --status [--json]
  mcp-share --stop <KEY|all>

OPTIONS:
  --name NAME       label for the shared daemon (socket <NAME>-<hash>.sock)
  --idle SECS       keep the server alive this long after the last client leaves (default 300)
  --key-env VAR     treat env var VAR as part of the server identity (repeatable)
  --key-cwd         treat the working directory as part of the server identity
  --no-reconnect    exit instead of respawning when the shared server goes away
  --status [--json] list running daemons, their clients, pids and RSS
  --stop KEY|all    ask daemon(s) to shut down now

Sockets and logs live in $XDG_RUNTIME_DIR/mcp-share/.
";

fn die(msg: &str) -> ! {
    eprintln!("mcp-share: {msg}\n\n{USAGE}");
    std::process::exit(2)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut o = Opts {
        name: None,
        idle: 300,
        key_env: vec![],
        key_cwd: false,
        no_reconnect: false,
        cmd: vec![],
    };
    let mut daemon_key: Option<String> = None;
    let mut i = 0;
    let need = |i: usize| -> String {
        args.get(i + 1)
            .cloned()
            .unwrap_or_else(|| die(&format!("{} needs a value", args[i])))
    };
    while i < args.len() {
        match args[i].as_str() {
            "--" => {
                o.cmd = args[i + 1..].to_vec();
                break;
            }
            "--name" => {
                o.name = Some(need(i));
                i += 1;
            }
            "--idle" => {
                o.idle = need(i)
                    .parse()
                    .unwrap_or_else(|_| die("--idle wants seconds"));
                i += 1;
            }
            "--key-env" => {
                o.key_env.push(need(i));
                i += 1;
            }
            "--key-cwd" => o.key_cwd = true,
            "--no-reconnect" => o.no_reconnect = true,
            "--daemon" => {
                daemon_key = Some(need(i));
                i += 1;
            }
            "--status" => std::process::exit(status::status(args.iter().any(|a| a == "--json"))),
            "--stop" => std::process::exit(status::stop(&need(i))),
            "-h" | "--help" => {
                print!("{USAGE}");
                return;
            }
            "-V" | "--version" => {
                println!("mcp-share {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            other => die(&format!("unknown option {other}")),
        }
        i += 1;
    }
    if o.cmd.is_empty() {
        die("missing server command after --");
    }
    let code = match daemon_key {
        Some(k) => daemon::run(&k, o.idle, &o.cmd),
        None => {
            let key = util::compute_key(o.name.as_deref(), &o.cmd, &o.key_env, o.key_cwd);
            proxy::run(&o, &key)
        }
    };
    std::process::exit(code)
}
