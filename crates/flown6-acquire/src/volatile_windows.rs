//! Platform part of `volatile.rs` for Windows: built-in tools (`netstat`, `arp`,
//! `route`, `tasklist`, `query`, `ipconfig`) and PowerShell/CIM, without windows. Every output
//! is kept under `raw/`; tools are called with their full path from `System32`.

use super::*;
use std::os::windows::process::CommandExt;
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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

fn system32(exe: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    PathBuf::from(root).join("System32").join(exe)
}

fn tool(exe: &str, args: &[&str]) -> Command {
    let mut c = Command::new(system32(exe));
    c.args(args).creation_flags(CREATE_NO_WINDOW);
    c
}

fn powershell(script: &str) -> Command {
    let mut c = Command::new(system32(r"WindowsPowerShell\v1.0\powershell.exe"));
    c.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        &format!("[Console]::OutputEncoding=[Text.Encoding]::UTF8; {script}"),
    ])
    .creation_flags(CREATE_NO_WINDOW);
    c
}

fn run_ps(c: &mut Ctx, shown: &str, raw: &str, script: &str) -> io::Result<String> {
    run_tool(c, powershell(script), shown, raw, decode_oem)
}

const SYSTEM_PS: &str = "$o=Get-CimInstance Win32_OperatingSystem; $c=Get-CimInstance Win32_ComputerSystem; $tz=[TimeZoneInfo]::Local; $n=[DateTime]::UtcNow; [pscustomobject]@{Host=$env:COMPUTERNAME; Domain=$c.Domain; Caption=$o.Caption; Version=$o.Version; Build=$o.BuildNumber; Boot=$o.LastBootUpTime.ToUniversalTime().ToString('o'); TimeZone=$tz.Id; TimeZoneName=$tz.DisplayName; OffsetSeconds=[int]$tz.GetUtcOffset($n).TotalSeconds; Utc=$n.ToString('o'); Local=[DateTime]::Now.ToString('o')} | ConvertTo-Json";

fn system(c: &mut Ctx) -> io::Result<()> {
    let t = now_ms();
    let mut si = SystemInfo {
        hostname: crate::live::LiveInfo::collect(false, Vec::new(), None).host,
        os: "Windows".into(),
        clock_utc: iso_ms(t),
        ..Default::default()
    };
    let text = run_ps(
        c,
        "PowerShell: Win32_OperatingSystem, TimeZoneInfo",
        "system_ps.json",
        SYSTEM_PS,
    )?;
    let v: serde_json::Value = serde_json::from_str(text.trim().trim_start_matches('\u{FEFF}'))
        .map_err(io::Error::other)?;
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    if let Some(cap) = s("Caption") {
        si.os = cap;
    }
    si.os_version = match (s("Version"), s("Build")) {
        (Some(a), Some(b)) => Some(format!("{a} (Build {b})")),
        (a, _) => a,
    };
    si.domain = s("Domain");
    si.boot_time = s("Boot");
    si.timezone = s("TimeZone");
    si.timezone_abbr = s("TimeZoneName");
    si.utc_offset_secs = v.get("OffsetSeconds").and_then(|x| x.as_i64());
    if let Some(off) = si.utc_offset_secs {
        si.clock_local = Some(iso_local(t, off));
    }
    si.uptime_secs = uptime_secs();
    c.records(
        "system",
        "PowerShell/CIM Win32_OperatingSystem, GetTickCount64",
        t,
        &[si],
    )
    .map(|_| ())
}

fn uptime_secs() -> Option<f64> {
    // SAFETY: GetTickCount64 has no preconditions.
    let ms = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
    Some(ms as f64 / 1000.0)
}

fn connections(c: &mut Ctx) -> io::Result<Vec<Connection>> {
    let t = now_ms();
    let text = run_tool(
        c,
        tool("netstat.exe", &["-ano"]),
        "netstat -ano",
        "netstat_ano.txt",
        decode_oem,
    )?;
    let list = parse_netstat_ano(&text);
    c.records("connections", "netstat -ano", t, &list)?;
    Ok(list)
}

fn arp(c: &mut Ctx) -> io::Result<()> {
    let t = now_ms();
    let text = run_tool(
        c,
        tool("arp.exe", &["-a"]),
        "arp -a",
        "arp_a.txt",
        decode_oem,
    )?;
    c.records("arp", "arp -a", t, &parse_arp_windows(&text))
        .map(|_| ())
}

fn routes(c: &mut Ctx) -> io::Result<()> {
    let t = now_ms();
    let text = run_tool(
        c,
        tool("route.exe", &["print"]),
        "route print",
        "route_print.txt",
        decode_oem,
    )?;
    c.records(
        "routes",
        "route print (IPv4 table; IPv6 only in raw/route_print.txt)",
        t,
        &parse_route_print(&text),
    )
    .map(|_| ())
}

const PROCESS_PS: &str = "Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId,Name,ExecutablePath,CommandLine,@{n='CreationDate';e={ if($_.CreationDate){ $_.CreationDate.ToUniversalTime().ToString('o') } }} | ConvertTo-Json -Compress";

fn processes(c: &mut Ctx) -> io::Result<Vec<Process>> {
    let t = now_ms();
    let cim = run_ps(
        c,
        "PowerShell: Get-CimInstance Win32_Process",
        "processes_cim.json",
        PROCESS_PS,
    )
    .and_then(|s| parse_cim_processes(&s));
    let tl = run_tool(
        c,
        tool("tasklist.exe", &["/v", "/fo", "csv"]),
        "tasklist /v /fo csv",
        "tasklist_v.csv",
        decode_oem,
    )
    .map(|s| parse_tasklist_csv(&s));
    let (mut list, source) = match (cim, &tl) {
        (Ok(l), _) => (l, "Win32_Process (CIM) + tasklist /v"),
        (Err(e), Ok(rows)) => {
            c.warn(format!(
                "Win32_Process not readable ({e}); tasklist only (without paths and command lines)"
            ));
            (
                rows.iter()
                    .map(|(pid, name, _, _)| Process {
                        pid: *pid,
                        name: name.clone(),
                        ..Default::default()
                    })
                    .collect(),
                "tasklist /v",
            )
        }
        (Err(e), Err(_)) => return Err(e),
    };
    if let Ok(rows) = &tl {
        let by_pid: BTreeMap<u32, (&String, &String)> =
            rows.iter().map(|(p, _, s, u)| (*p, (s, u))).collect();
        for p in &mut list {
            if let Some((sess, user)) = by_pid.get(&p.pid) {
                p.session = (!sess.is_empty()).then(|| (*sess).clone());
                // `N/A` or translated, if not readable without permissions.
                p.user = (user.contains('\\')).then(|| (*user).clone());
            }
        }
    }
    c.records("processes", source, t, &list)?;
    Ok(list)
}

fn sessions(c: &mut Ctx) -> io::Result<()> {
    let t = now_ms();
    // `query user` is missing in Windows Home and returns exit code 1 if nobody is logged on.
    let text = run_tool(
        c,
        tool("query.exe", &["user"]),
        "query user",
        "query_user.txt",
        decode_oem,
    )?;
    c.records("sessions", "query user", t, &parse_query_user(&text))
        .map(|_| ())
}

const ADAPTER_PS: &str = "Get-CimInstance Win32_NetworkAdapterConfiguration -Filter 'IPEnabled=True' | Select-Object InterfaceIndex,Description,MACAddress,MTU,IPAddress,IPSubnet,DefaultIPGateway,DNSServerSearchOrder | ConvertTo-Json";

fn interfaces(c: &mut Ctx) -> io::Result<()> {
    let t = now_ms();
    let _ = run_tool(
        c,
        tool("ipconfig.exe", &["/all"]),
        "ipconfig /all",
        "ipconfig_all.txt",
        decode_oem,
    )
    .map_err(|e| c.warn(e.to_string()));
    let text = run_ps(
        c,
        "PowerShell: Win32_NetworkAdapterConfiguration",
        "adapters_cim.json",
        ADAPTER_PS,
    )?;
    c.records(
        "interfaces",
        "Win32_NetworkAdapterConfiguration (CIM); ipconfig /all in raw/",
        t,
        &parse_cim_adapters(&text)?,
    )
    .map(|_| ())
}
