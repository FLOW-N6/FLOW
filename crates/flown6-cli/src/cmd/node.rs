//! `flowN6 node`: this machine as a node in network mode (ADR 0034), without a window.

use crate::out::{CliResult, input, internal};
use std::path::PathBuf;

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub action: Option<Action>,
    /// Name of the node (default: host name or the stored name).
    #[arg(long)]
    pub name: Option<String>,
    /// Port (default 7346).
    #[arg(long)]
    pub port: Option<u16>,
    /// Roles, comma-separated: imager, processor, agent, case, ai.
    #[arg(long, value_delimiter = ',')]
    pub roles: Option<Vec<String>>,
    /// Share as `name=path`, can be given several times (e.g. `--share cases=/mnt/cases`).
    #[arg(long = "share")]
    pub shares: Vec<String>,
    /// This many processing runs at the same time: a number (1–16) or `auto` (from cores and
    /// free memory, like the local limit of concurrent runs). New nodes: `auto`; an existing
    /// node keeps its stored number until this option changes it.
    #[arg(long, value_parser = parse_slots, value_name = "auto|N")]
    pub slots: Option<u32>,
    /// Keep network mode, sharing and the values given here in `net.json` after this run: FLOW
    /// and `view --app flow` then listen in the LAN as a node too. Without it they apply only
    /// while this command runs.
    #[arg(long)]
    pub persist: bool,
    /// Catalog directory; default FLOWN6_CATALOG.
    #[arg(long)]
    pub catalog: Option<PathBuf>,
    /// Config folder (e.g. for autostart under a different account).
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,
    // Keys for encrypted volumes (BitLocker, LUKS), see `super::Unlock`.
    #[command(flatten)]
    pub unlock: super::Unlock,
}

#[derive(clap::Subcommand)]
pub enum Action {
    /// Show the current pairing code of the running node.
    Code {
        /// Replace it by a new one (e.g. when the old one was seen by the wrong person); the
        /// running node uses the new one at once.
        #[arg(long)]
        new: bool,
    },
    /// Orchestrators paired with this node: list them, or remove one (it can then no longer give
    /// jobs or open cases here; a running node applies this within seconds).
    Peers {
        /// Identifier, name or fingerprint (or its beginning) of the orchestrator to remove.
        #[arg(long, value_name = "ID|NAME")]
        remove: Option<String>,
    },
    /// Browser access to the cases of this node (server mode): show or change the settings.
    /// Without options: show them. A running node takes changes over within seconds.
    Browser(Box<BrowserArgs>),
    /// Start the node at system startup (Windows: task "FLOW Node"; Linux: print a systemd unit).
    Autostart {
        /// Remove the autostart again.
        #[arg(long)]
        remove: bool,
    },
}

#[derive(clap::Args)]
pub struct BrowserArgs {
    /// Switch browser access on.
    #[arg(long, conflicts_with = "disable")]
    pub enable: bool,
    /// Switch browser access off (everyone is signed out).
    #[arg(long)]
    pub disable: bool,
    /// HTTPS port for browsers (default 7347).
    #[arg(long)]
    pub port: Option<u16>,
    /// Certificate chain (PEM) for browsers; with `--key`. Empty text: self-signed.
    #[arg(long, requires = "key")]
    pub cert: Option<String>,
    /// Private key (PEM) of the certificate.
    #[arg(long, requires = "cert")]
    pub key: Option<String>,
    /// A session ends this many hours after signing in.
    #[arg(long)]
    pub session_hours: Option<u32>,
    /// Memory for the caches of all open cases together, in MiB; 0: automatic (from the
    /// machine's memory). Takes effect when the node starts.
    #[arg(long)]
    pub memory_budget_mib: Option<u64>,
    /// Cases held open at the same time; 0: automatic (from the memory budget). Takes effect
    /// when the node starts.
    #[arg(long)]
    pub max_open_cases: Option<usize>,
    /// Threads of one vector search; 0: automatic (from the cores). Takes effect when the node
    /// starts.
    #[arg(long)]
    pub vector_threads: Option<usize>,
    /// Name of the local administrator. The password comes from the environment variable
    /// FLOWN6_ADMIN_PASSWORD or is asked for; it is never an argument.
    #[arg(long, conflicts_with = "no_admin")]
    pub admin: Option<String>,
    /// Remove the local administrator.
    #[arg(long)]
    pub no_admin: bool,
    /// Directory server: `ldaps://host` or `ldap://host` (StartTLS).
    #[arg(long, conflicts_with = "no_ldap")]
    pub ldap_url: Option<String>,
    /// Search base, e.g. `DC=example,DC=org`.
    #[arg(long)]
    pub ldap_base: Option<String>,
    /// Filter for people with `{user}` (default `(sAMAccountName={user})`).
    #[arg(long)]
    pub ldap_user_filter: Option<String>,
    /// Sign-in name sent to the directory with `{user}`, e.g. `{user}@example.org`.
    #[arg(long)]
    pub ldap_user_bind: Option<String>,
    /// Service account (DN) for searching; its password comes from FLOWN6_LDAP_PASSWORD or is
    /// asked for.
    #[arg(long)]
    pub ldap_bind_dn: Option<String>,
    /// Filter for groups with `{dn}`/`{user}`, e.g. `(member={dn})`.
    #[arg(long)]
    pub ldap_group_filter: Option<String>,
    /// Active Directory: also groups reached through other groups.
    #[arg(long)]
    pub ldap_nested_groups: Option<bool>,
    /// PEM file with the certificate authority of the directory server.
    #[arg(long)]
    pub ldap_ca: Option<String>,
    /// Remove the directory server.
    #[arg(long)]
    pub no_ldap: bool,
    /// Principals that may open every case, comma-separated (`group:FLOW-Admins,user:anna`).
    #[arg(long, value_delimiter = ',')]
    pub admins: Option<Vec<String>>,
    /// Who may work on a case: `PATH=group:a,user:b`; can be given several times. Replaces the
    /// entry of that case.
    #[arg(long = "grant")]
    pub grants: Vec<String>,
    /// Who may only view a case: `PATH=group:a,user:b`; can be given several times.
    #[arg(long = "view")]
    pub views: Vec<String>,
    /// Remove a case from the grants; can be given several times.
    #[arg(long = "revoke")]
    pub revokes: Vec<String>,
    /// Try a sign-in with the saved settings and show groups and cases of the person. The
    /// password comes from FLOWN6_TEST_PASSWORD or is asked for.
    #[arg(long)]
    pub test: Option<String>,
    /// Show the newest entries of the audit log (default 50), newest first.
    #[arg(long, num_args = 0..=1, default_missing_value = "50", value_name = "N")]
    pub audit: Option<usize>,
}

/// `--slots`: `auto` (stored as 0) or 1..=16.
fn parse_slots(s: &str) -> Result<u32, String> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("auto") {
        return Ok(flown6_net::config::AUTO_SLOTS);
    }
    match s.parse::<u32>() {
        Ok(n) if (1..=flown6_net::config::MAX_SLOTS).contains(&n) => Ok(n),
        _ => Err(format!(
            "expected `auto` or a number from 1 to {}",
            flown6_net::config::MAX_SLOTS
        )),
    }
}

/// A secret from the environment or typed in; never from the command line (process lists).
fn secret(var: &str, prompt: &str) -> Result<String, crate::out::CliError> {
    if let Ok(v) = std::env::var(var)
        && !v.is_empty()
    {
        return Ok(v);
    }
    eprint!("{prompt}: ");
    let mut line = String::new();
    let n = std::io::stdin().read_line(&mut line).map_err(internal)?;
    // No answer because stdin is closed: cancelled (exit 3, CLI contract).
    if n == 0 {
        eprintln!();
        return Err(crate::out::abort(anyhow::anyhow!(
            "{prompt}: no answer (stdin closed); set {var} instead"
        )));
    }
    let line = line.trim_end_matches(['\r', '\n']).to_string();
    if line.is_empty() {
        return Err(input(anyhow::anyhow!("{prompt}: nothing entered")));
    }
    Ok(line)
}

fn split_grant(s: &str, flag: &str) -> Result<(String, Vec<String>), crate::out::CliError> {
    let (case, who) = s.rsplit_once('=').ok_or_else(|| {
        input(anyhow::anyhow!(
            "{flag} expects PATH=principal,…, not `{s}`"
        ))
    })?;
    let who = who
        .split(',')
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect();
    Ok((case.trim().to_string(), who))
}

fn browser(a: &Args, b: &BrowserArgs, json: bool) -> CliResult {
    use flown6_net::browser::BrowserConfig;
    use serde_json::{Value, json};
    let dir = config_dir(a)
        .ok_or_else(|| input(anyhow::anyhow!("No configuration folder")))?
        .join("net");
    let api = |e: flown6_view::api::ApiError| input(anyhow::anyhow!("{}", e.1));
    let current = BrowserConfig::load_strict(&dir).map_err(|e| {
        flown6_log::report_any!(e);
        input(anyhow::anyhow!("{e}"))
    })?;

    let mut patch = serde_json::Map::new();
    if b.enable || b.disable {
        patch.insert("enabled".into(), json!(b.enable));
    }
    if let Some(v) = b.port {
        patch.insert("port".into(), json!(v));
    }
    if let (Some(c), Some(k)) = (&b.cert, &b.key) {
        patch.insert("certFile".into(), json!(c));
        patch.insert("keyFile".into(), json!(k));
    }
    if let Some(v) = b.session_hours {
        patch.insert("sessionHours".into(), json!(v));
    }
    // 0 = automatic: the key is removed, so the node derives the value from the machine.
    let auto = |v: u64| if v == 0 { Value::Null } else { json!(v) };
    if let Some(v) = b.memory_budget_mib {
        patch.insert("memoryBudgetMiB".into(), auto(v));
    }
    if let Some(v) = b.max_open_cases {
        patch.insert("maxOpenCases".into(), auto(v as u64));
    }
    if let Some(v) = b.vector_threads {
        patch.insert("vectorSearchThreads".into(), auto(v as u64));
    }
    if b.no_admin {
        patch.insert("admin".into(), Value::Null);
    } else if let Some(name) = &b.admin {
        let password = secret(
            "FLOWN6_ADMIN_PASSWORD",
            "Password of the local administrator (at least 12 characters)",
        )?;
        patch.insert(
            "admin".into(),
            json!({ "name": name, "password": password }),
        );
    }
    let ldap_touched = b.ldap_url.is_some()
        || b.ldap_base.is_some()
        || b.ldap_user_filter.is_some()
        || b.ldap_user_bind.is_some()
        || b.ldap_bind_dn.is_some()
        || b.ldap_group_filter.is_some()
        || b.ldap_nested_groups.is_some()
        || b.ldap_ca.is_some();
    if b.no_ldap {
        patch.insert("ldap".into(), Value::Null);
    } else if ldap_touched {
        let mut l = current
            .ldap
            .clone()
            .unwrap_or_else(|| serde_json::from_value(json!({})).unwrap_or_default());
        let had_password = !l.bind_password.is_empty();
        let set = |target: &mut String, v: &Option<String>| {
            if let Some(v) = v {
                *target = v.trim().to_string();
            }
        };
        set(&mut l.url, &b.ldap_url);
        set(&mut l.base_dn, &b.ldap_base);
        set(&mut l.user_filter, &b.ldap_user_filter);
        set(&mut l.user_bind, &b.ldap_user_bind);
        set(&mut l.group_filter, &b.ldap_group_filter);
        set(&mut l.ca_file, &b.ldap_ca);
        if let Some(v) = b.ldap_nested_groups {
            l.nested_groups = v;
        }
        let mut v = serde_json::to_value(&l).map_err(internal)?;
        v["keepBindPassword"] = json!(had_password);
        if let Some(dn) = &b.ldap_bind_dn {
            v["bindDn"] = json!(dn.trim());
            if !dn.trim().is_empty() {
                v["bindPassword"] = json!(secret(
                    "FLOWN6_LDAP_PASSWORD",
                    "Password of the service account"
                )?);
                v["keepBindPassword"] = json!(false);
            }
        }
        patch.insert("ldap".into(), v);
    }
    if let Some(v) = &b.admins {
        patch.insert("admins".into(), json!(v));
    }
    if !(b.grants.is_empty() && b.views.is_empty() && b.revokes.is_empty()) {
        // Paths are compared the way they are stored: resolved on this machine.
        let key = |p: &str| {
            let p = flown6_view::launcher::user_path(p);
            p.canonicalize().unwrap_or(p).display().to_string()
        };
        let mut grants = current.grants.clone();
        let entry = |grants: &mut Vec<flown6_net::browser::Grant>, case: &str| -> usize {
            let k = key(case);
            match grants.iter().position(|g| g.case == k) {
                Some(i) => i,
                None => {
                    grants.push(flown6_net::browser::Grant {
                        case: k,
                        ..Default::default()
                    });
                    grants.len() - 1
                }
            }
        };
        for g in &b.grants {
            let (case, who) = split_grant(g, "--grant")?;
            let i = entry(&mut grants, &case);
            grants[i].principals = who;
        }
        for g in &b.views {
            let (case, who) = split_grant(g, "--view")?;
            let i = entry(&mut grants, &case);
            grants[i].readers = who;
        }
        for r in &b.revokes {
            let k = key(r);
            grants.retain(|g| g.case != k);
        }
        patch.insert("grants".into(), json!(grants));
    }

    let patch_was_empty = patch.is_empty();
    let cfg = if patch.is_empty() {
        current
    } else {
        if patch.get("enabled") == Some(&json!(true)) {
            // The node's certificate must exist before the listener starts.
            flown6_net::Identity::load_or_create(&dir).map_err(internal)?;
        }
        flown6_view::net::browser::update_file(&dir, Value::Object(patch)).map_err(api)?
    };

    if let Some(user) = &b.test {
        let password = secret("FLOWN6_TEST_PASSWORD", &format!("Password of {user}"))?;
        let cases = flown6_view::net::browser::offered_in(&dir, &cfg);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(internal)?;
        let r = rt.block_on(flown6_view::net::browser::try_sign_in(
            &cfg, &cases, user, &password,
        ));
        let ok = r["ok"] == json!(true);
        if json {
            crate::out::json("node-browser-test", &r)?;
        } else if ok {
            println!(
                "{} ({}){}",
                r["name"].as_str().unwrap_or(""),
                r["login"].as_str().unwrap_or(""),
                if r["admin"] == json!(true) {
                    " – administrator"
                } else {
                    ""
                }
            );
            for g in r["groups"].as_array().into_iter().flatten() {
                println!("  group {}", g.as_str().unwrap_or(""));
            }
            for c in r["cases"].as_array().into_iter().flatten() {
                println!(
                    "  case  {}{}",
                    c["case"].as_str().unwrap_or(""),
                    if c["viewOnly"] == json!(true) {
                        " (view only)"
                    } else {
                        ""
                    }
                );
            }
        }
        // Same exit code with and without `--json`.
        if !ok {
            return Err(input(anyhow::anyhow!(
                "{}",
                r["error"].as_str().unwrap_or("Sign-in failed")
            )));
        }
        return Ok(());
    }

    if let Some(n) = b.audit {
        let events = flown6_view::net::browser::audit_tail(&dir, n);
        if json {
            crate::out::json("node-browser-audit", &json!({ "events": events }))?;
        } else {
            for e in &events {
                let s = |k: &str| e[k].as_str().unwrap_or("").to_string();
                let repeats = e["repeats"].as_u64().map_or(String::new(), |n| {
                    format!("  ({n} more, {} to {})", s("first"), s("last"))
                });
                println!(
                    "{}  {:<28} {:<20} {:<16} {}{repeats}",
                    s("at"),
                    s("event"),
                    s("user"),
                    s("address"),
                    s("case")
                );
            }
        }
        return Ok(());
    }

    let view = cfg.redacted();
    if json {
        return crate::out::json(
            "node-browser",
            &json!({ "browser": view, "auditFile": dir.join(flown6_view::net::browser::AUDIT_FILE) }),
        );
    }
    println!("Browser access: {}", if cfg.enabled { "on" } else { "off" });
    println!("  Port:                {}", cfg.port);
    println!(
        "  Certificate:         {}",
        if cfg.cert_file.is_empty() {
            "self-signed for this computer (trust net/browser-cert.pem once on the clients, otherwise browsers warn)"
        } else {
            &cfg.cert_file
        }
    );
    println!(
        "  Local administrator: {}",
        cfg.admin
            .as_ref()
            .map(|a| a.name.as_str())
            .unwrap_or("none")
    );
    match &cfg.ldap {
        Some(l) => println!("  Directory server:    {} (base {})", l.url, l.base_dn),
        None => println!("  Directory server:    none"),
    }
    println!(
        "  Administrators:      {}",
        if cfg.admins.is_empty() {
            "–".into()
        } else {
            cfg.admins.join(", ")
        }
    );
    for g in &cfg.grants {
        println!("  Case {}", g.case);
        println!(
            "    may work: {}",
            if g.principals.is_empty() {
                "administrators only".into()
            } else {
                g.principals.join(", ")
            }
        );
        if !g.readers.is_empty() {
            println!("    view only: {}", g.readers.join(", "));
        }
    }
    let auto = |v: Option<String>| v.unwrap_or_else(|| "automatic".into());
    println!(
        "  Memory budget:       {}",
        auto(cfg.memory_budget_mib.map(|m| format!("{m} MiB")))
    );
    println!(
        "  Open cases at most:  {}",
        auto(cfg.max_open_cases.map(|n| n.to_string()))
    );
    println!(
        "  Vector search:       {}",
        auto(cfg.vector_search_threads.map(|n| format!("{n} threads")))
    );
    println!(
        "  Audit log:           {}",
        dir.join(flown6_view::net::browser::AUDIT_FILE).display()
    );
    // The pairing code file exists while a node server runs with this configuration.
    let running = dir.join(flown6_view::net::node::CODE_FILE).is_file();
    if cfg.enabled && !running {
        println!("Needs a running node with the role `case` (`flowN6 node --roles case`).");
    } else if !patch_was_empty && running {
        println!(
            "The running node takes the changes over within seconds (memory and threads: at its next start)."
        );
    }
    Ok(())
}

fn config_dir(a: &Args) -> Option<PathBuf> {
    a.config
        .clone()
        .or_else(|| flown6_view::launcher::config_dir(&flown6_view::ViewOptions::default()))
}

pub fn run(a: Args, json: bool) -> CliResult {
    match a.action {
        Some(Action::Code { new }) => code(&a, new, json),
        Some(Action::Peers { ref remove }) => peers(&a, remove.as_deref(), json),
        Some(Action::Browser(ref b)) => browser(&a, b, json),
        Some(Action::Autostart { remove }) => autostart(&a, remove, json),
        None => serve(a, json),
    }
}

fn code(a: &Args, new: bool, json: bool) -> CliResult {
    let dir = config_dir(a).ok_or_else(|| input(anyhow::anyhow!("No configuration folder")))?;
    let f = dir.join("net").join(flown6_view::net::node::CODE_FILE);
    let c = std::fs::read_to_string(&f).map_err(|_| {
        input(anyhow::anyhow!(
            "No pairing code: is the node running? ({})",
            f.display()
        ))
    })?;
    // The running node reads the file before every pairing (`current_code`).
    let c = if new {
        let next = flown6_net::pairing::new_code();
        flown6_net::config::write_private(&f, next.as_bytes()).map_err(internal)?;
        next
    } else {
        c
    };
    if json {
        return crate::out::json("node-code", &serde_json::json!({ "pairingCode": c.trim() }));
    } else {
        println!("{}", c.trim());
    }
    Ok(())
}

/// `flowN6 node peers [--remove …]`: the orchestrators in `net.json` of this node.
fn peers(a: &Args, remove: Option<&str>, json: bool) -> CliResult {
    use serde_json::json;
    let dir = config_dir(a)
        .ok_or_else(|| input(anyhow::anyhow!("No configuration folder")))?
        .join("net");
    let mut cfg = flown6_net::NetConfig::load_strict(&dir).map_err(|e| {
        flown6_log::report_any!(e);
        input(anyhow::anyhow!("{e}"))
    })?;
    let mut removed = None;
    if let Some(which) = remove.map(str::trim).filter(|s| !s.is_empty()) {
        let low = which.to_lowercase();
        let hits: Vec<usize> = cfg
            .peers
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                p.id.eq_ignore_ascii_case(which)
                    || p.name.eq_ignore_ascii_case(which)
                    || p.fingerprint
                        .to_lowercase()
                        .starts_with(&low.replace(':', ""))
                    || p.id.to_lowercase().starts_with(&low)
            })
            .map(|(i, _)| i)
            .collect();
        let i = match hits.as_slice() {
            [i] => *i,
            [] => {
                return Err(input(anyhow::anyhow!(
                    "No paired orchestrator matches `{which}` (see `flowN6 node peers`)"
                )));
            }
            _ => {
                return Err(input(anyhow::anyhow!(
                    "`{which}` matches several orchestrators; give the identifier"
                )));
            }
        };
        removed = Some(cfg.peers.remove(i));
        cfg.save(&dir).map_err(internal)?;
    }
    if json {
        return crate::out::json(
            "node-peers",
            &json!({ "peers": cfg.peers, "removed": removed }),
        );
    }
    if let Some(p) = &removed {
        println!("Removed: {} ({})", p.name, p.id);
    }
    if cfg.peers.is_empty() {
        println!("No orchestrator is paired with this node.");
    }
    for p in &cfg.peers {
        let when = flown6_acquire::volatile::iso_ms(p.paired_ms);
        println!("{:<24} {}  paired {when}", p.name, p.id);
        println!("  fingerprint {}", p.fingerprint);
    }
    Ok(())
}

fn serve(a: Args, json: bool) -> CliResult {
    let roles = match &a.roles {
        Some(list) => Some(
            list.iter()
                .map(|r| {
                    serde_json::from_value::<flown6_net::Role>(serde_json::json!(
                        r.trim().to_lowercase()
                    ))
                    .map_err(|_| {
                        input(anyhow::anyhow!(
                            "Unknown role `{r}` (imager, processor, agent, case, ai)"
                        ))
                    })
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        None => None,
    };
    let shares = a
        .shares
        .iter()
        .map(|s| {
            let (n, p) = s
                .split_once('=')
                .ok_or_else(|| input(anyhow::anyhow!("--share expects name=path, not `{s}`")))?;
            Ok(flown6_net::Share {
                name: n.trim().to_string(),
                path: p.trim().to_string(),
            })
        })
        .collect::<Result<Vec<_>, crate::out::CliError>>()?;
    let opts = flown6_view::ViewOptions {
        catalog: a.catalog.clone().or_else(crate::env_catalog),
        config_dir: a.config.clone(),
        keys: super::keys(),
        ..Default::default()
    };
    let setup = flown6_view::net::NodeSetup {
        name: a.name.clone(),
        port: a.port,
        roles,
        shares,
        slots: a.slots,
        persist: a.persist,
    };
    let persist = a.persist;
    flown6_view::net::run_node(opts, setup, |v| {
        if json {
            println!("{}", serde_json::json!({ "node": v, "flown6_json": { "version": crate::out::JSON_VERSION, "kind": "node" } }));
        } else {
            println!("FLOW Node “{}”", v["name"].as_str().unwrap_or(""));
            println!("  Address:      {}", v["addr"].as_str().unwrap_or("?"));
            println!("  Identifier:   {}", v["id"].as_str().unwrap_or(""));
            println!("  Fingerprint:  {}", v["fingerprint"].as_str().unwrap_or(""));
            println!("  Roles:        {}", v["roles"]);
            let slots = v["slots"].as_u64().unwrap_or(0);
            let runs = if slots == 1 { "run" } else { "runs" };
            if v["slotsAuto"] == serde_json::json!(true) {
                println!("  Processing:   {slots} {runs} at a time (automatic)");
            } else {
                println!("  Processing:   {slots} {runs} at a time");
            }
            println!("  Pairing code: {}   (in the orchestrator: Settings › Network mode › Add node)", v["pairingCode"].as_str().unwrap_or("–"));
            println!(
                "  The code is replaced after a successful pairing (or after {} wrong attempts); the current one: `flowN6 node code` or {}",
                flown6_net::pairing::WRONG_PER_CODE,
                v["codeFile"].as_str().unwrap_or("")
            );
            if persist {
                println!("  Network mode and sharing are saved: FLOW and `view --app flow` listen in the LAN too until switched off in FLOW (Settings › Network mode).");
            } else {
                println!("  Network mode and sharing apply only while this command runs (keep them with --persist).");
            }
            println!("Stop with Ctrl+C.");
        }
    })
    .map_err(|e| { flown6_log::report_any!(e); if e.is_input_error() { input(e) } else { internal(e) } })
}

/// Windows: scheduled task at system startup (account SYSTEM, highest privileges – the imager needs
/// access to storage devices). Linux/macOS: print a unit to copy.
fn autostart(a: &Args, remove: bool, json: bool) -> CliResult {
    let exe = std::env::current_exe().map_err(internal)?;
    let dir = config_dir(a).ok_or_else(|| input(anyhow::anyhow!("No configuration folder")))?;
    if cfg!(windows) {
        let out = if remove {
            std::process::Command::new("schtasks")
                .args(["/Delete", "/TN", "FLOW Node", "/F"])
                .output()
        } else {
            let tr = format!("\"{}\" node --config \"{}\"", exe.display(), dir.display());
            std::process::Command::new("schtasks")
                .args([
                    "/Create",
                    "/TN",
                    "FLOW Node",
                    "/SC",
                    "ONSTART",
                    "/RU",
                    "SYSTEM",
                    "/RL",
                    "HIGHEST",
                    "/F",
                    "/TR",
                ])
                .arg(tr)
                .output()
        }
        .map_err(internal)?;
        if !out.status.success() {
            return Err(input(anyhow::anyhow!(
                "schtasks: {} (run as administrator)",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        if json {
            return crate::out::json(
                "node-autostart",
                &serde_json::json!({ "platform": "windows", "task": "FLOW Node", "removed": remove }),
            );
        }
        println!(
            "{}",
            if remove {
                "Autostart “FLOW Node” removed."
            } else {
                "Autostart “FLOW Node” set up (at system startup, account SYSTEM)."
            }
        );
        return Ok(());
    }
    // Linux/macOS: nothing is changed, the commands or the unit are printed to be applied.
    let unit_path = "/etc/systemd/system/flown6-node.service";
    if remove {
        let cmd = format!("systemctl disable --now flown6-node.service && rm {unit_path}");
        if json {
            return crate::out::json(
                "node-autostart",
                &serde_json::json!({ "platform": "systemd", "removed": true, "command": cmd }),
            );
        }
        println!("{cmd}");
        return Ok(());
    }
    let unit = format!(
        "[Unit]
Description=FLOW Node (ADR 0034)
After=network-online.target remote-fs.target
Wants=network-online.target

[Service]
ExecStart=\"{}\" node --config \"{}\"
Restart=on-failure

[Install]
WantedBy=multi-user.target",
        exe.display(),
        dir.display()
    );
    if json {
        return crate::out::json(
            "node-autostart",
            &serde_json::json!({
                "platform": "systemd",
                "removed": false,
                "unitPath": unit_path,
                "unit": unit,
                "command": "systemctl enable --now flown6-node",
            }),
        );
    }
    println!("# {unit_path}  (then: systemctl enable --now flown6-node)\n{unit}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_auto_or_a_number() {
        assert_eq!(parse_slots("auto"), Ok(flown6_net::config::AUTO_SLOTS));
        assert_eq!(parse_slots(" AUTO "), Ok(flown6_net::config::AUTO_SLOTS));
        assert_eq!(parse_slots("4"), Ok(4));
        assert!(parse_slots("0").is_err());
        assert!(parse_slots("17").is_err());
        assert!(parse_slots("many").is_err());
    }
}
