//! Public HTTP(S) only. No credentials, proxy configuration, cookie jar,
//! auto-follow or ambient client configuration. Check every hop and pin it.
use super::*;
use std::{
    io::Seek,
    net::{IpAddr, ToSocketAddrs},
    process::{Command, Stdio},
    thread,
};
use url::Host;

pub(super) struct Client {
    pub deadline: Instant,
}
fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            !v.is_private()
                && !v.is_loopback()
                && !v.is_link_local()
                && !v.is_documentation()
                && !matches!(
                    v.octets(),
                    [0 | 224..=255, ..]
                        | [100, 64..=127, ..]
                        | [192, 0, 0, _]
                        | [192, 88, 99, _]
                        | [198, 18 | 19, ..]
                )
        }
        IpAddr::V6(v) => {
            // Ordinary global unicast only. Exclude special-purpose, test,
            // documentation and tunnelling prefixes, including 6to4.
            let [a, b, ..] = v.segments();
            (0x2000..=0x3fff).contains(&a)
                && a != 0x2002
                && !(a == 0x2001 && (b < 0x200 || b == 0xdb8))
                && !(a == 0x3fff && b <= 0xfff)
        }
    }
}
pub(super) fn parse(s: &str) -> Result<Url> {
    ensure!(
        s.len() <= 4096
            && !s
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || c == '\\'),
        "invalid URL"
    );
    let mut url = Url::parse(s)?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && matches!(url.port_or_known_default(), Some(80 | 443)),
        "public web URL required"
    );
    ensure!(
        !url.query_pairs().any(|(k, _)| matches!(
            k.to_ascii_lowercase().as_str(),
            "token"
                | "api_key"
                | "apikey"
                | "password"
                | "auth"
                | "access_token"
                | "x-amz-signature"
        )),
        "credential-bearing URL"
    );
    match url.host().context("host required")? {
        Host::Domain(host) => {
            let host = host.trim_end_matches('.');
            ensure!(
                host.contains('.')
                    && ![
                        "localhost",
                        "local",
                        "localdomain",
                        "lan",
                        "home",
                        "internal",
                        "invalid",
                        "onion"
                    ]
                    .iter()
                    .any(|s| host.ends_with(&format!(".{s}"))),
                "public domain required"
            )
        }
        Host::Ipv4(a) => ensure!(public(a.into()), "non-public IPv4"),
        Host::Ipv6(a) => ensure!(public(a.into()), "non-public IPv6"),
    }
    url.set_fragment(None);
    Ok(url)
}
/// No stdin to inherit, no shell. Redirect to a private temporary file so a
/// child that writes a large document can always be stopped and reaped.
pub(super) fn capture(cmd: &mut Command, deadline: Instant, limit: u64) -> Result<Vec<u8>> {
    ensure!(Instant::now() < deadline, "time limit");
    let mut file = tempfile::tempfile()?;
    let mut child = cmd
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(file.try_clone()?)
        .stderr(Stdio::null())
        .spawn()?;
    let status = loop {
        if let Ok(Some(status)) = child.try_wait() {
            break status;
        }
        if Instant::now() >= deadline || !file.metadata().is_ok_and(|meta| meta.len() <= limit) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("native helper exceeded time or output limit")
        }
        thread::sleep(Duration::from_millis(15))
    };
    ensure!(status.success(), "native helper failed ({status})");
    ensure!(
        file.metadata()?.len() <= limit,
        "document exceeds byte limit"
    );
    file.rewind()?;
    let mut data = Vec::new();
    file.take(limit + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= limit, "document exceeds byte limit");
    Ok(data)
}
impl Fetch for Client {
    fn get(&mut self, url: Url) -> Result<Document> {
        let mut url = parse(url.as_str())?;
        let is_openalex = url.host_str() == Some("api.openalex.org");
        for _ in 0..=4 {
            let left = self.deadline.saturating_duration_since(Instant::now());
            ensure!(!left.is_zero(), "time limit");
            let mut cmd = Command::new("/usr/bin/curl");
            cmd.arg("--disable").args([
                "--silent",
                "--globoff",
                "--noproxy",
                "*",
                "--proto",
                "=https,http",
                "--connect-timeout",
                "8",
                "--max-filesize",
                &MAX_SOURCE.to_string(),
                "--user-agent",
                "Kamimusuhi-Research/1.0",
                "--write-out",
                "\n%{http_code}\n%{redirect_url}\n%{content_type}",
            ]);
            if let Some(Host::Domain(domain)) = url.host() {
                let host = domain.to_string();
                let port = url.port_or_known_default().context("port")?;
                let ips = util::call_with_timeout(left.min(Duration::from_secs(8)), move || {
                    (host.as_str(), port)
                        .to_socket_addrs()
                        .map(|s| s.map(|addr| addr.ip()).collect::<Vec<_>>())
                })
                .context("DNS timeout")??;
                ensure!(
                    !ips.is_empty() && ips.iter().all(|a| public(*a)),
                    "non-public DNS response"
                );
                let addr = ips.iter().find(|a| a.is_ipv4()).unwrap_or(&ips[0]);
                let pin = if addr.is_ipv6() {
                    format!("[{addr}]")
                } else {
                    addr.to_string()
                };
                cmd.arg("--resolve").arg(format!("{domain}:{port}:{pin}"));
            }
            cmd.arg("--max-time")
                .arg(format!(
                    "{:.3}",
                    self.deadline
                        .saturating_duration_since(Instant::now())
                        .as_secs_f64()
                ))
                .arg("--url")
                .arg(url.as_str());
            let mut bytes = capture(&mut cmd, self.deadline, MAX_SOURCE + 8192)?;
            let mut fields = bytes.rsplitn(4, |b| *b == b'\n');
            let mime = std::str::from_utf8(fields.next().context("content type")?)?
                .split(';')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            let target = std::str::from_utf8(fields.next().context("location")?)?;
            let code =
                std::str::from_utf8(fields.next().context("HTTP status")?)?.parse::<u16>()?;
            if matches!(code, 301 | 302 | 303 | 307 | 308) {
                let next = parse(target)?;
                ensure!(
                    url.scheme() != "https" || next.scheme() == "https",
                    "blocked downgrade"
                );
                if is_openalex {
                    ensure!(
                        url.origin() == next.origin(),
                        "OpenAlex redirect left origin"
                    )
                }
                url = next;
                continue;
            }
            ensure!(code == 200, "HTTP {code}");
            let n = fields.next().context("body")?.len();
            ensure!(
                n > 0 && n as u64 <= MAX_SOURCE,
                "empty or oversized response"
            );
            bytes.truncate(n);
            return Ok(Document { url, mime, bytes });
        }
        bail!("redirect limit")
    }
}

#[test]
fn refuses_local_destinations_and_credentials() {
    for s in [
        "file:///tmp/a",
        "https://user@example.org",
        "http://localhost",
        "http://x.local",
        "http://x.internal",
        "http://127.1",
        "http://0x7f000001",
        "https://10.2.1.7",
        "http://100.80.1.4",
        "http://169.254.169.254",
        "http://192.168.0.2",
        "http://198.18.0.1",
        "http://[::1]",
        "http://[::ffff:7f00:1]",
        "http://[2002:7f00:1::]",
        "http://[fd00::1]",
        "http://example.org:9000/",
        "https://example.org/?token=private",
    ] {
        assert!(parse(s).is_err(), "{s}");
    }
    assert!(parse("https://example.org/a?q=article").is_ok());
}
