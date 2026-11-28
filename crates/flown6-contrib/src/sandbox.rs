//! Network isolation of the agent runner with a model on this machine (ADR 0081): a network
//! namespace on Linux, a sandbox profile on macOS.
//!
//! The Node guard (`agent/runner/net-guard.ts`) patches the runtime from inside; this adds a wall
//! the process cannot patch: the runner starts in its own user and network namespace
//! (`unshare -rn`) that has only a loopback device and no route. The one way out is a bridge for
//! the local model: inside, the runner listens on `127.0.0.1:<model port>` and passes each
//! connection to a Unix socket (`FLOWN6_NET_BRIDGE=<socket>|<port>`); outside, this module
//! connects each one to the model's host and port, and to nothing else. The `flowN6 mcp` child of
//! the runner inherits the namespace, so its own model call takes the same bridge.
//!
//! Without `unshare`/`ip` or with user namespaces switched off (some distributions, containers)
//! the runner starts as before, guarded by the Node guard alone; [`NetSandbox::start`] says why.
//! Level `model` (a host on the network) has no namespace: the bridge would have to forward name
//! resolution and TLS to one host, which the guard already pins.
//!
//! macOS: the runner starts under `sandbox-exec` with a profile that denies every network
//! operation except connections to `localhost:<model port>` and to the system's name service
//! (`localhost` is resolved through it). No bridge is needed; the runner reaches the model
//! directly. `sandbox-exec` is marked deprecated by Apple but ships with every macOS and is what
//! the system's own services use; without it the Node guard alone applies, as on Linux.
//!
//! Windows has no counterpart a normal user can set up: an AppContainer blocks loopback unless an
//! administrator exempts it, and firewall rules per program need administrator rights too. There
//! the Node guard alone applies.

/// The isolation of one runner start. Linux: the bridge; dropping it closes the socket and removes
/// its folder. macOS: the profile.
pub struct NetSandbox {
    #[cfg(target_os = "linux")]
    inner: linux::Bridge,
    #[cfg(target_os = "macos")]
    profile: String,
}

impl NetSandbox {
    /// Starts the bridge to `host:port` (a loopback model). `Err` with the reason if the
    /// namespace is not available on this system.
    pub fn start(host: &str, port: u16) -> Result<NetSandbox, String> {
        #[cfg(target_os = "linux")]
        {
            linux::available()?;
            Ok(NetSandbox {
                inner: linux::Bridge::start(host, port)?,
            })
        }
        #[cfg(target_os = "macos")]
        {
            let _ = host;
            let profile = macos::profile(port);
            macos::available(&profile)?;
            Ok(NetSandbox { profile })
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (host, port);
            Err("no network isolation without administrator rights on this system".into())
        }
    }

    /// The runner command wrapped so that it starts inside the namespace (Linux) or the sandbox
    /// profile (macOS).
    pub fn wrap(&self, command: &[String]) -> Vec<String> {
        #[cfg(target_os = "macos")]
        {
            let mut v = vec![
                "sandbox-exec".to_string(),
                "-p".into(),
                self.profile.clone(),
            ];
            v.extend(command.iter().cloned());
            v
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::wrap_namespace(command)
        }
    }

    #[cfg_attr(target_os = "macos", allow(dead_code))]
    fn wrap_namespace(command: &[String]) -> Vec<String> {
        let mut v: Vec<String> = [
            "unshare",
            "--user",
            "--map-root-user",
            "--net",
            "--",
            "sh",
            "-c",
            "ip link set lo up && exec \"$@\"",
            "flown6-sandbox",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        v.extend(command.iter().cloned());
        v
    }

    /// Environment for the runner: where the bridge is and on which port to listen inside
    /// (Linux; macOS needs no bridge).
    pub fn env(&self) -> Option<(String, String)> {
        #[cfg(target_os = "linux")]
        {
            Some((
                "FLOWN6_NET_BRIDGE".into(),
                format!("{}|{}", self.inner.socket.display(), self.inner.port),
            ))
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }
}

/// Host and port of a model URL (`http://localhost:1234/v1` → `("localhost", 1234)`); the
/// scheme's default port when none is given.
pub fn host_port(url: &str) -> Option<(String, u16)> {
    let host = crate::model::url_host(url)?;
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let port = match hostport.rsplit_once(']') {
        Some((_, p)) => p.strip_prefix(':'),
        None => hostport.split_once(':').map(|(_, p)| p),
    };
    let port = match port {
        Some(p) => p.parse().ok()?,
        None if url.starts_with("https://") => 443,
        None => 80,
    };
    Some((host, port))
}

#[cfg(target_os = "macos")]
mod macos {
    use std::sync::{Mutex, OnceLock};

    /// Sandbox profile: everything as usual except the network – only `localhost:<port>` and the
    /// name service (which resolves `localhost`).
    pub fn profile(port: u16) -> String {
        format!(
            "(version 1)\n(allow default)\n(deny network*)\n\
             (allow network-outbound (remote ip \"localhost:{port}\"))\n\
             (allow network-outbound (literal \"/private/var/run/mDNSResponder\"))\n"
        )
    }

    /// Whether `sandbox-exec` accepts the profile here; probed once per process and port.
    pub fn available(profile: &str) -> Result<(), String> {
        static PROBED: OnceLock<Mutex<Vec<(String, Result<(), String>)>>> = OnceLock::new();
        let probed = PROBED.get_or_init(Default::default);
        if let Some((_, r)) = probed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(p, _)| p == profile)
        {
            return r.clone();
        }
        let r = std::process::Command::new("sandbox-exec")
            .args(["-p", profile, "/usr/bin/true"])
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("`sandbox-exec` cannot be started ({e})"))
            .and_then(|out| {
                if out.status.success() {
                    Ok(())
                } else {
                    Err(format!(
                        "sandbox profile refused: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    ))
                }
            });
        probed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((profile.to_string(), r.clone()));
        r
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::io;
    use std::net::{Shutdown, TcpStream};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::thread::JoinHandle;

    /// Whether `unshare -rn` and `ip` work here; probed once per process.
    pub fn available() -> Result<(), String> {
        static PROBE: OnceLock<Result<(), String>> = OnceLock::new();
        PROBE
            .get_or_init(|| {
                let out = std::process::Command::new("unshare")
                    .args(["--user", "--map-root-user", "--net", "--", "sh", "-c"])
                    .arg("ip link set lo up")
                    .stdin(std::process::Stdio::null())
                    .output()
                    .map_err(|e| format!("`unshare` cannot be started ({e})"))?;
                if out.status.success() {
                    Ok(())
                } else {
                    Err(format!(
                        "user/network namespace not available: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    ))
                }
            })
            .clone()
    }

    pub struct Bridge {
        _dir: tempfile::TempDir,
        pub socket: PathBuf,
        pub port: u16,
        stop: Arc<AtomicBool>,
        accept: Option<JoinHandle<()>>,
    }

    impl Bridge {
        pub fn start(host: &str, port: u16) -> Result<Bridge, String> {
            let dir = tempfile::Builder::new()
                .prefix("flown6-net-")
                .tempdir()
                .map_err(|e| format!("bridge folder: {e}"))?;
            let socket = dir.path().join("model.sock");
            let listener =
                UnixListener::bind(&socket).map_err(|e| format!("bridge socket: {e}"))?;
            let stop = Arc::new(AtomicBool::new(false));
            let (host, s) = (host.to_string(), stop.clone());
            let accept = std::thread::Builder::new()
                .name("flown6-net-bridge".into())
                .spawn(move || {
                    for conn in listener.incoming() {
                        if s.load(Ordering::SeqCst) {
                            break;
                        }
                        let Ok(inside) = conn else { continue };
                        let host = host.clone();
                        std::thread::spawn(move || {
                            if let Ok(out) = TcpStream::connect((host.as_str(), port)) {
                                let _ = pipe(inside, out);
                            }
                        });
                    }
                })
                .map_err(|e| format!("bridge thread: {e}"))?;
            Ok(Bridge {
                _dir: dir,
                socket,
                port,
                stop,
                accept: Some(accept),
            })
        }
    }

    impl Drop for Bridge {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            // Wakes the accept loop so that it sees the flag.
            let _ = UnixStream::connect(&self.socket);
            if let Some(h) = self.accept.take() {
                let _ = h.join();
            }
        }
    }

    /// Copies both directions until either side closes.
    fn pipe(inside: UnixStream, out: TcpStream) -> io::Result<()> {
        let (mut in_r, mut in_w) = (inside.try_clone()?, inside);
        let (mut out_r, mut out_w) = (out.try_clone()?, out);
        let up = std::thread::spawn(move || {
            let _ = io::copy(&mut in_r, &mut out_w);
            let _ = out_w.shutdown(Shutdown::Write);
        });
        let _ = io::copy(&mut out_r, &mut in_w);
        let _ = in_w.shutdown(Shutdown::Write);
        let _ = up.join();
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn host_and_port_of_model_urls() {
        assert_eq!(
            host_port("http://localhost:1234/v1"),
            Some(("localhost".into(), 1234))
        );
        assert_eq!(host_port("http://[::1]:8080/x"), Some(("::1".into(), 8080)));
        assert_eq!(
            host_port("http://127.0.0.1/"),
            Some(("127.0.0.1".into(), 80))
        );
        assert_eq!(
            host_port("https://u:p@example.org/v1"),
            Some(("example.org".into(), 443))
        );
        assert_eq!(host_port("http://localhost:x/"), None);
    }

    /// Inside the namespace nothing but the bridge leads out: a TCP listener on the host's
    /// loopback is unreachable directly, and reachable through the bridge's port.
    #[cfg(target_os = "linux")]
    #[test]
    fn runner_in_namespace_reaches_only_the_model_port() {
        use std::io::{Read, Write};
        if let Err(why) = linux::available() {
            eprintln!("skipped: {why}");
            return;
        }
        let model = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = model.local_addr().unwrap().port();
        let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let other_port = other.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for c in model.incoming() {
                let mut c = c.unwrap();
                let mut b = [0u8; 4];
                c.read_exact(&mut b).unwrap();
                c.write_all(b"pong").unwrap();
            }
        });
        let sb = NetSandbox::start("127.0.0.1", port).unwrap();
        let (k, v) = sb.env().unwrap();
        let (sock, _) = v.split_once('|').unwrap();
        // Inside: a forwarder like the runner's (socat-free: bash + /dev/tcp is not a listener, so
        // check the two directions separately). Direct: the other port and the model port fail.
        let direct = format!(
            "exec 3<>/dev/tcp/127.0.0.1/{other_port} && echo reached-other; \
             exec 4<>/dev/tcp/127.0.0.1/{port} && echo reached-model-directly; echo done"
        );
        let cmd = sb.wrap(&["bash".into(), "-c".into(), direct]);
        let out = std::process::Command::new(&cmd[0])
            .args(&cmd[1..])
            .env(&k, &v)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("done"),
            "{text} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!text.contains("reached"), "{text}");
        // The bridge socket (shared file system) leads to the model and nowhere else.
        let mut s = std::os::unix::net::UnixStream::connect(sock).unwrap();
        s.write_all(b"ping").unwrap();
        let mut b = [0u8; 4];
        s.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"pong");
        drop(other);
    }

    /// macOS: under the profile the model port is reachable directly, any other port is not.
    #[cfg(target_os = "macos")]
    #[test]
    fn runner_in_sandbox_reaches_only_the_model_port() {
        use std::io::{Read, Write};
        let model = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = model.local_addr().unwrap().port();
        let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let other_port = other.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for c in model.incoming() {
                let mut c = c.unwrap();
                let mut b = [0u8; 4];
                c.read_exact(&mut b).unwrap();
                c.write_all(b"pong").unwrap();
            }
        });
        // `sandbox-exec` ships with every macOS: a refused profile is a bug here, not a skip.
        let sb = NetSandbox::start("localhost", port).unwrap();
        assert!(sb.env().is_none());
        let script = format!(
            "exec 3<>/dev/tcp/127.0.0.1/{other_port} && echo reached-other; \
             exec 4<>/dev/tcp/127.0.0.1/{port} && printf ping >&4 && head -c 4 <&4 && echo; echo done"
        );
        let cmd = sb.wrap(&["/bin/bash".into(), "-c".into(), script]);
        let out = std::process::Command::new(&cmd[0])
            .args(&cmd[1..])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(text.contains("done"), "{text} {err}");
        assert!(!text.contains("reached-other"), "{text}");
        assert!(text.contains("pong"), "{text} {err}");
        drop(other);
    }
}
