//! Platform part of `volatile.rs` for macOS: built-in tools (`ps`, `lsof`, `netstat`,
//! `who`, `ifconfig`, `arp`, `sysctl`, `sw_vers`) with full path; every output is kept under
//! `raw/`.

use super::*;
use std::process::Command;

/// Number of areas (progress).
pub const STEPS: u64 = 8;

pub fn run(ctx: &mut Ctx) -> Result<()> {
    ctx.step("system", "System time and system information", system)?;
    let mut conns = Vec::new();
    ctx.step("connections", "Network connections", |c| {
        conns = connections(c)?;
        Ok(())
    })?;
    ctx.step("arp", "ARP cache", arp)?;
    ctx.step("routes", "Routes", routes)?;
    let mut procs = Vec::new();
    ctx.step("processes", "Processes", |c| {
        procs = processes(c)?;
        Ok(())
    })?;
    ctx.step("listening", "Open ports", |c| {
        let l = listening(&conns, &procs);
        c.records(
            "listening",
            "connections.json + processes.json",
            now_ms(),
            &l,
        )
        .map(|_| ())
    })?;
    ctx.step("sessions", "Logged-on users", sessions)?;
    ctx.step("interfaces", "Network interfaces", interfaces)?;
    Ok(())
}

fn utf8(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn tool(c: &mut Ctx, exe: &str, args: &[&str], raw: &str) -> io::Result<String> {
    let mut cmd = Command::new(exe);
    cmd.args(args).env("LC_ALL", "C");
    let shown = format!("{exe} {}", args.join(" "));
    run_tool(c, cmd, shown.trim(), raw, utf8)
}

fn system(c: &mut Ctx) -> io::Result<()> {
    let t = now_ms();
    let mut si = SystemInfo {
        hostname: crate::live::LiveInfo::collect(false, Vec::new(), None).host,
        os: "macOS".into(),
        ..Default::default()
    };
    fill_clock(&mut si, t);
    if let Ok(v) = tool(c, "/usr/bin/sw_vers", &[], "sw_vers.txt") {
        let get = |k: &str| {
            v.lines()
                .find_map(|l| l.trim().strip_prefix(k))
                .map(|x| x.trim_start_matches(':').trim().to_string())
        };
        if let Some(n) = get("ProductName") {
            si.os = n;
        }
        si.os_version = match (get("ProductVersion"), get("BuildVersion")) {
            (Some(a), Some(b)) => Some(format!("{a} (Build {b})")),
            (a, _) => a,
        };
    }
    if let Ok(k) = tool(c, "/usr/bin/uname", &["-a"], "uname_a.txt") {
        si.kernel = Some(k.trim().to_string());
    }
    if let Ok(b) = tool(
        c,
        "/usr/sbin/sysctl",
        &["-n", "kern.boottime"],
        "sysctl_boottime.txt",
    ) && let Some(secs) = parse_kern_boottime(&b)
    {
        si.boot_time = Some(iso_ms(secs * 1000));
        si.uptime_secs = Some((t - secs * 1000) as f64 / 1000.0);
    }
    c.records(
        "system",
        "sw_vers, uname -a, sysctl kern.boottime, localtime_r",
        t,
        &[si],
    )
    .map(|_| ())
}

fn connections(c: &mut Ctx) -> io::Result<Vec<Connection>> {
    let t = now_ms();
    let lsof = tool(c, "/usr/sbin/lsof", &["-nP", "-i"], "lsof_nP_i.txt");
    let netstat = tool(c, "/usr/sbin/netstat", &["-anv"], "netstat_anv.txt");
    let (list, source) = match (lsof, netstat) {
        (Ok(l), _) if !parse_lsof(&l).is_empty() => {
            (parse_lsof(&l), "lsof -nP -i (netstat -anv in raw/)")
        }
        (_, Ok(n)) => (parse_netstat_bsd(&n), "netstat -anv (without processes)"),
        (Ok(l), Err(_)) => (parse_lsof(&l), "lsof -nP -i"),
        (Err(e), Err(_)) => return Err(e),
    };
    c.records("connections", source, t, &list)?;
    Ok(list)
}

fn arp(c: &mut Ctx) -> io::Result<()> {
    let t = now_ms();
    let text = tool(c, "/usr/sbin/arp", &["-an"], "arp_an.txt")?;
    c.records("arp", "arp -an", t, &parse_arp_bsd(&text))
        .map(|_| ())
}

fn routes(c: &mut Ctx) -> io::Result<()> {
    let t = now_ms();
    let text = tool(c, "/usr/sbin/netstat", &["-rn"], "netstat_rn.txt")?;
    c.records("routes", "netstat -rn", t, &parse_netstat_rn(&text))
        .map(|_| ())
}

/// Local time (`ps lstart`) in Unix seconds via `mktime` (accounts for daylight saving time).
fn local_to_unix(y: i64, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> Option<i64> {
    // SAFETY: `tm` is plain data.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = (y - 1900) as i32;
    tm.tm_mon = mo as i32 - 1;
    tm.tm_mday = d as i32;
    tm.tm_hour = h as i32;
    tm.tm_min = mi as i32;
    tm.tm_sec = s as i32;
    tm.tm_isdst = -1;
    // SAFETY: `tm` is valid and fully initialized.
    let t = unsafe { libc::mktime(&mut tm) };
    (t != -1).then_some(t as i64)
}

fn processes(c: &mut Ctx) -> io::Result<Vec<Process>> {
    let t = now_ms();
    let main = tool(
        c,
        "/bin/ps",
        &["-axww", "-o", "pid=,ppid=,user=,lstart=,comm="],
        "ps_main.txt",
    )?;
    let args = tool(c, "/bin/ps", &["-axww", "-o", "pid=,args="], "ps_args.txt")
        .map(|s| parse_ps_args(&s))
        .unwrap_or_default();
    let list: Vec<Process> = parse_ps(&main)
        .into_iter()
        .map(|(pid, ppid, user, start, comm)| Process {
            pid,
            ppid: Some(ppid),
            name: comm.rsplit('/').next().unwrap_or(&comm).to_string(),
            exe: comm.starts_with('/').then(|| comm.clone()),
            cmdline: args.get(&pid).cloned(),
            user: Some(user),
            start_time: start
                .and_then(|(y, mo, d, h, mi, s)| local_to_unix(y, mo, d, h, mi, s))
                .map(|s| iso_ms(s * 1000)),
            ..Default::default()
        })
        .collect();
    c.records(
        "processes",
        "ps -axww -o pid,ppid,user,lstart,comm / args",
        t,
        &list,
    )?;
    Ok(list)
}

fn sessions(c: &mut Ctx) -> io::Result<()> {
    let t = now_ms();
    let text = tool(c, "/usr/bin/who", &[], "who.txt")?;
    c.records(
        "sessions",
        "who (Anmeldezeit in Ortszeit)",
        t,
        &parse_who(&text),
    )
    .map(|_| ())
}

fn interfaces(c: &mut Ctx) -> io::Result<()> {
    let t = now_ms();
    let _ = tool(c, "/sbin/ifconfig", &["-a"], "ifconfig_a.txt").map_err(|e| c.warn(e.to_string()));
    let list = ifaddrs()?;
    c.records(
        "interfaces",
        "getifaddrs; ifconfig -a in raw/ (MAC-Adressen)",
        t,
        &list,
    )
    .map(|_| ())
}
