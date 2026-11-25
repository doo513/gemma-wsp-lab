use reqwest::{Client, Url};
use scraper::{Html, Selector};
use serde_json::{json, Value};
use std::{net::IpAddr, time::Duration};

fn external_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let [x, y, ..] = a.octets();
            !(a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                || a.is_documentation()
                || x == 0
                || x >= 224
                || x == 100 && (64..128).contains(&y)
                || x == 198 && (18..20).contains(&y)
                || x == 192 && y == 0)
        }
        IpAddr::V6(a) => {
            let s = a.segments();
            s[0] & 0xe000 == 0x2000 && s[0] != 0x2001 && s[0] != 0x2002
        }
    }
}

async fn public_target(url: &Url) -> Result<(String, Vec<std::net::SocketAddr>), String> {
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("Only public HTTPS pages on port 443 are supported".into());
    }
    let host = url
        .domain()
        .ok_or("A public DNS hostname is required")?
        .to_owned();
    let peers = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::net::lookup_host((host.as_str(), 443)),
    )
    .await
    .map_err(|_| "DNS timeout")?
    .map_err(|e| e.to_string())?
    .collect::<Vec<_>>();
    if peers.is_empty() || peers.iter().any(|p| !external_ip(p.ip())) {
        return Err("Non-public destination".into());
    }
    Ok((host, peers))
}

async fn download(mut url: Url) -> Result<(Url, String), String> {
    for _ in 0..4 {
        let (host, peers) = public_target(&url).await?;
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(&host, &peers)
            .timeout(Duration::from_secs(10))
            .user_agent("AIRI Companion/0.1")
            .build()
            .map_err(|e| e.to_string())?;
        let mut res = client
            .get(url.clone())
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if res.status().is_redirection() {
            let loc = res
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or("Missing redirect")?;
            url = url.join(loc).map_err(|e| e.to_string())?;
            continue;
        }
        res = res.error_for_status().map_err(|e| e.to_string())?;
        let mime = res
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !(mime.starts_with("text/") || mime.contains("xml") || mime.contains("json")) {
            return Err("Unsupported document format".into());
        }
        let mut bytes = Vec::new();
        while let Some(c) = res.chunk().await.map_err(|e| e.to_string())? {
            if bytes.len() + c.len() > 2_000_000 {
                return Err("Document exceeds 2 MB".into());
            }
            bytes.extend_from_slice(&c)
        }
        return Ok((url, String::from_utf8_lossy(&bytes).into_owned()));
    }
    Err("Redirect limit exceeded".into())
}

pub fn search_url(q: &str) -> Url {
    let mut u = Url::parse("https://www.bing.com/search").unwrap();
    u.query_pairs_mut().append_pair("q", q);
    u
}
pub async fn search(q: &str) -> Result<Value, String> {
    let mut u = search_url(q);
    u.query_pairs_mut().append_pair("format", "rss");
    let (_, body) = download(u).await?;
    let doc = roxmltree::Document::parse(&body)
        .map_err(|_| "Search provider returned an invalid feed")?;
    let hits = doc
        .descendants()
        .filter(|n| n.has_tag_name("item"))
        .take(5)
        .map(|n| {
            let field = |k: &str| {
                n.children()
                    .find(|c| c.has_tag_name(k))
                    .and_then(|c| c.text())
                    .unwrap_or("")
                    .chars()
                    .take(500)
                    .collect::<String>()
            };
            json!({"title":field("title"),"url":field("link"),"snippet":field("description")})
        })
        .collect::<Vec<_>>();
    Ok(json!({"results":hits}))
}
pub async fn read(url: &str) -> Result<Value, String> {
    let (u, raw) = download(Url::parse(url).map_err(|e| e.to_string())?).await?;
    let html = Html::parse_document(&raw);
    let sel = Selector::parse("p, h1, h2, h3, pre, main li, article li").unwrap();
    let mut text = String::new();
    for n in html.select(&sel) {
        text.extend(
            n.text()
                .flat_map(str::split_whitespace)
                .flat_map(|s| s.chars().chain(std::iter::once(' ')))
                .take(3200),
        );
        text.push('\n');
        if text.len() > 8500 {
            break;
        }
    }
    if text.trim().is_empty() && !raw.trim_start().starts_with('<') {
        text = raw
    }
    if text.trim().is_empty() {
        return Err("No readable static text on this page".into());
    }
    let title = html
        .select(&Selector::parse("title").unwrap())
        .next()
        .map(|n| {
            n.text()
                .collect::<String>()
                .chars()
                .take(180)
                .collect::<String>()
        });
    Ok(json!({"url":u.as_str(),"title":title,"text":text.chars().take(2800).collect::<String>()}))
}

pub async fn terminal_curl(raw: &str, method: &str) -> Result<Value, String> {
    if !matches!(method, "GET" | "HEAD") {
        return Err("GET 또는 HEAD만 지원합니다.".into());
    }
    let url = Url::parse(raw).map_err(|e| e.to_string())?;
    let (host, peers) = public_target(&url).await?;
    let ip = peers.iter().find(|a| a.is_ipv4()).unwrap_or(&peers[0]).ip();
    let addr = match ip {
        IpAddr::V6(a) => format!("[{a}]"),
        IpAddr::V4(a) => a.to_string(),
    };
    let exe =
        std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot unavailable")?)
            .join("System32/curl.exe");
    let mut cmd = tokio::process::Command::new(exe);
    cmd.args([
        "--disable",
        "--globoff",
        "--silent",
        "--show-error",
        "--noproxy",
        "*",
        "--proto",
        "=https",
        "--max-time",
        "12",
        "--max-filesize",
        "2097152",
        "--resolve",
        &format!("{host}:443:{addr}"),
    ]);
    cmd.arg(if method == "HEAD" {
        "--head"
    } else {
        "--include"
    })
    .arg("--url")
    .arg(url.as_str());
    let result = super::process::run(cmd, None, 15).await?;
    let (headers, body) = result
        .split_once("\r\n\r\n")
        .or_else(|| result.split_once("\n\n"))
        .unwrap_or((&result, ""));
    let status = headers.lines().next().unwrap_or("");
    let meta = headers
        .lines()
        .skip(1)
        .filter(|s| {
            [
                "content-type:",
                "content-length:",
                "date:",
                "last-modified:",
                "cache-control:",
            ]
            .iter()
            .any(|k| s.to_lowercase().starts_with(k))
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"method":method,"url":url.as_str(),"status":status,"headers":meta,"body":if method=="GET"{body.chars().take(2600).collect::<String>()}else{String::new()}}),
    )
}
