//! Platform part of `volatile.rs` for Linux: everything directly from `/proc`, `/sys` and `utmp`,
//! without external programs.

use super::*;
use std::collections::HashMap;
use std::fs;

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

fn read_trim(p: &str) -> Option<String> {
    fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn system(c: &mut Ctx) -> io::Result<()> {
    let t = now_ms();
    let mut si = SystemInfo {
        hostname: read_trim("/proc/sys/kernel/hostname").unwrap_or_default(),
        domain: read_trim("/proc/sys/kernel/domainname").filter(|d| d != "(none)"),
        os: fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|s| parse_os_release(&s))
            .unwrap_or_else(|| "Linux".into()),
        os_version: read_trim("/proc/sys/kernel/osrelease"),
        kernel: read_trim("/proc/version"),
        ..Default::default()
    };
    fill_clock(&mut si, t);
    if let Ok(stat) = fs::read_to_string("/proc/stat") {
        si.boot_time = parse_btime(&stat).map(|b| iso_ms(b * 1000));
    }
    if let Ok(up) = fs::read("/proc/uptime") {
        c.raw("proc_uptime.txt", &up);
        si.uptime_secs = String::from_utf8_lossy(&up)
            .split_whitespace()
            .next()
            .and_then(|x| x.parse().ok());
    }
    if let Ok(v) = fs::read("/proc/version") {
        c.raw("proc_version.txt", &v);
    }
    if crate::is_wsl() {
        c.warn("Linux under WSL: only the Linux environment is collected, not the Windows system underneath.".into());
    }
    c.records(
        "system",
        "/proc/sys/kernel, /proc/stat, /proc/uptime, /etc/os-release",
        t,
        &[si],
    )
    .map(|_| ())
}

fn pids() -> Vec<u32> {
    let mut v: Vec<u32> = fs::read_dir("/proc")
        .map(|rd| {
            rd.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
                .collect()
        })
        .unwrap_or_default();
    v.sort_unstable();
    v
}

/// Socket inode → (pid, name) via `/proc/<pid>/fd` (without root only own processes).
fn socket_owners() -> HashMap<u64, (u32, String)> {
    let mut map = HashMap::new();
    for pid in pids() {
        let Ok(rd) = fs::read_dir(format!("/proc/{pid}/fd")) else {
            continue;
        };
        let name = read_trim(&format!("/proc/{pid}/comm")).unwrap_or_default();
        for e in rd.flatten() {
            let Ok(l) = fs::read_link(e.path()) else {
                continue;
            };
            let s = l.to_string_lossy();
            if let Some(n) = s
                .strip_prefix("socket:[")
                .and_then(|x| x.strip_suffix(']'))
                .and_then(|x| x.parse::<u64>().ok())
            {
                map.entry(n).or_insert_with(|| (pid, name.clone()));
            }
        }
    }
    map
}

fn connections(c: &mut Ctx) -> io::Result<Vec<Connection>> {
    let t = now_ms();
    let mut all = Vec::new();
    let mut read_any = false;
    for proto in ["tcp", "tcp6", "udp", "udp6"] {
        let p = format!("/proc/net/{proto}");
        match fs::read(&p) {
            Ok(b) => {
                read_any = true;
                c.raw(&format!("proc_net_{proto}.txt"), &b);
                all.extend(parse_proc_net(&String::from_utf8_lossy(&b), proto));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => c.warn(format!("{p}: {e}")),
        }
    }
    if !read_any {
        return Err(io::Error::other("/proc/net not readable"));
    }
    let owners = socket_owners();
    let mut unknown = 0usize;
    for x in &mut all {
        match x.inode.filter(|i| *i != 0).and_then(|i| owners.get(&i)) {
            Some((pid, name)) => {
                x.pid = Some(*pid);
                x.process = Some(name.clone());
            }
            None if x.inode.is_some_and(|i| i != 0) => unknown += 1,
            None => {}
        }
    }
    if unknown > 0 {
        c.log(format!(
            "{unknown} sockets without an associated process (missing permissions or already terminated)"
        ));
    }
    c.records(
        "connections",
        "/proc/net/{tcp,tcp6,udp,udp6} + /proc/<pid>/fd",
        t,
        &all,
    )?;
    Ok(all)
}

fn processes(c: &mut Ctx) -> io::Result<Vec<Process>> {
    let t = now_ms();
    let btime = fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|s| parse_btime(&s));
    // SAFETY: sysconf has no preconditions.
    let tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let tck = if tck > 0 { tck as u64 } else { 100 };
    let users = fs::read_to_string("/etc/passwd")
        .map(|s| parse_passwd(&s))
        .unwrap_or_default();
    let mut out = Vec::new();
    for pid in pids() {
        let dir = format!("/proc/{pid}");
        // Processes terminated in the meantime drop out here.
        let Ok(stat) = fs::read_to_string(format!("{dir}/stat")) else {
            continue;
        };
        let Some((_, comm, state, ppid, start)) = parse_proc_stat(&stat) else {
            continue;
        };
        let uid = fs::read_to_string(format!("{dir}/status"))
            .ok()
            .and_then(|s| parse_status_uid(&s));
        out.push(Process {
            pid,
            ppid: Some(ppid),
            name: comm,
            exe: fs::read_link(format!("{dir}/exe"))
                .ok()
                .map(|p| p.display().to_string()),
            cmdline: fs::read(format!("{dir}/cmdline"))
                .ok()
                .map(|b| join_cmdline(&b))
                .filter(|s| !s.is_empty()),
            user: uid.map(|u| users.get(&u).cloned().unwrap_or_else(|| u.to_string())),
            uid,
            start_time: btime.map(|b| iso_ms(b * 1000 + (start * 1000 / tck) as i64)),
            session: None,
            state: Some(state),
        });
    }
    c.records(
        "processes",
        "/proc/<pid>/{stat,status,cmdline,exe}",
        t,
        &out,
    )?;
    Ok(out)
}

fn arp(c: &mut Ctx) -> io::Result<()> {
    let t = now_ms();
    let b = fs::read("/proc/net/arp")?;
    c.raw("proc_net_arp.txt", &b);
    let a = parse_proc_arp(&String::from_utf8_lossy(&b));
    c.records("arp", "/proc/net/arp", t, &a).map(|_| ())
}

fn routes(c: &mut Ctx) -> io::Result<()> {
    let t = now_ms();
    let mut all = Vec::new();
    let b = fs::read("/proc/net/route")?;
    c.raw("proc_net_route.txt", &b);
    all.extend(parse_proc_route(&String::from_utf8_lossy(&b)));
    if let Ok(b) = fs::read("/proc/net/ipv6_route") {
        c.raw("proc_net_ipv6_route.txt", &b);
        all.extend(parse_proc_ipv6_route(&String::from_utf8_lossy(&b)));
    }
    c.records("routes", "/proc/net/route + /proc/net/ipv6_route", t, &all)
        .map(|_| ())
}

fn sessions(c: &mut Ctx) -> io::Result<()> {
    let t = now_ms();
    let mut source = "utmp not present";
    let mut list = Vec::new();
    for p in ["/run/utmp", "/var/run/utmp"] {
        if let Ok(b) = fs::read(p) {
            c.raw("utmp", &b);
            list = parse_utmp(&b);
            source = p;
            break;
        }
    }
    if source.starts_with("utmp") {
        c.log("No utmp file: logged-in users cannot be determined".into());
    }
    c.records("sessions", source, t, &list).map(|_| ())
}

fn interfaces(c: &mut Ctx) -> io::Result<()> {
    let t = now_ms();
    let mut list = ifaddrs()?;
    for i in &mut list {
        let base = format!("/sys/class/net/{}", i.name);
        i.mac = read_trim(&format!("{base}/address")).filter(|m| m != "00:00:00:00:00:00");
        i.mtu = read_trim(&format!("{base}/mtu")).and_then(|m| m.parse().ok());
        if let Some(st) = read_trim(&format!("{base}/operstate")) {
            i.description = Some(format!("operstate {st}"));
        }
    }
    c.records("interfaces", "getifaddrs + /sys/class/net", t, &list)
        .map(|_| ())
}
