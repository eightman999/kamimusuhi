//! Browser regression runner for a newly launched, private Chrome profile.
//! Only the ephemeral resident or the local standalone viewer can be loaded.
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    fs,
    net::TcpStream,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tungstenite::{Message, WebSocket, client};

struct Chrome(Child, TempDir);
impl Drop for Chrome {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(Some(_))) {
            return;
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
pub struct Page {
    chrome: Chrome,
    wire: WebSocket<TcpStream>,
    session: Option<String>,
    counter: u32,
    origin: String,
    pub files: Vec<String>,
    pub posts: Vec<String>,
}
impl Drop for Page {
    fn drop(&mut self) {
        self.session = None;
        self.counter += 1;
        let _ = self.wire.send(Message::Text(
            json!({"id":self.counter,"method":"Browser.close"})
                .to_string()
                .into(),
        ));
        for _ in 0..50 {
            if matches!(self.chrome.0.try_wait(), Ok(Some(_))) {
                break;
            }
            thread::sleep(Duration::from_millis(35));
        }
    }
}
impl Page {
    pub fn open(url: &str, width: u32, height: u32, mobile: bool) -> Result<Self> {
        Self::launch(
            url,
            width,
            height,
            mobile,
            "document.getElementById('hMio3d')?.stats?.frame >= 2",
        )
    }
    pub fn motion(url: &str) -> Result<Self> {
        ensure!(url.starts_with("file:///"), "offline test page required");
        Self::launch(
            url,
            800,
            800,
            false,
            "typeof window.SculptIO?.verify === 'function'",
        )
    }

    fn attach(&mut self, target: &str, width: u32, height: u32, mobile: bool) -> Result<()> {
        let response = self.call(
            "Target.attachToTarget",
            json!({"targetId":target,"flatten":true}),
        )?;
        self.session = Some(response["sessionId"].as_str().context("session")?.into());
        for cmd in ["Page.enable", "Runtime.enable", "Network.enable"] {
            self.call(cmd, json!({}))?;
        }
        self.call("Network.setBypassServiceWorker", json!({"bypass":true}))?;
        self.call(
            "Emulation.setDeviceMetricsOverride",
            json!({"width":width,"height":height,"mobile":mobile,"deviceScaleFactor":1}),
        )?;

        Ok(())
    }
    fn launch(url: &str, width: u32, height: u32, mobile: bool, ready: &str) -> Result<Self> {
        let file = url.starts_with("file:///") && url.ends_with("/Mio.html");
        ensure!(
            file || url
                .strip_prefix("http://127.0.0.1:")
                .and_then(|v| v.strip_suffix('/'))
                .is_some_and(|p| p.parse::<u16>().is_ok_and(|n| n > 0)),
            "local test origin only"
        );
        let dir = tempfile::Builder::new().prefix("mio-ui-").tempdir()?;
        let mut cmd = Command::new(
            match std::env::var("KAMIMUSUHI_BROWSER_CHANNEL").as_deref() {
                Ok("chromium") if cfg!(target_os = "macos") => {
                    "/Applications/Chromium.app/Contents/MacOS/Chromium"
                }
                Ok("chromium") => "chromium",
                Ok("chrome") | Err(_) if cfg!(target_os = "macos") => {
                    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
                }
                Ok("chrome") => "google-chrome",
                Err(_) => "chromium",
                _ => bail!("supported browser channels are chrome and chromium"),
            },
        );
        cmd.args([
            "--headless=new",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-extensions",
            "--disable-sync",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-default-apps",
            "--disable-domain-reliability",
            "--disable-client-side-phishing-detection",
            "--disable-breakpad",
            "--mute-audio",
            "--autoplay-policy=no-user-gesture-required",
            "--remote-debugging-address=127.0.0.1",
            "--remote-debugging-port=0",
            "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE localhost, EXCLUDE 127.0.0.1",
        ])
        .arg(format!("--user-data-dir={}", dir.path().display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        if std::env::var_os("MIO_SOFTWARE_GL").is_some() {
            cmd.args([
                "--use-gl=angle",
                "--use-angle=swiftshader",
                "--enable-unsafe-swiftshader",
            ]);
        } else if cfg!(target_os = "macos") {
            cmd.args(["--use-gl=angle", "--use-angle=metal"]);
        }
        let mut chrome = Chrome(
            cmd.arg("about:blank")
                .spawn()
                .context("QA requires local Chrome")?,
            dir,
        );
        let start = Instant::now();
        let (port, path) = loop {
            if let Ok(text) = fs::read_to_string(chrome.1.path().join("DevToolsActivePort")) {
                let mut lines = text.lines();
                if let (Some(port), Some(path)) = (lines.next(), lines.next())
                    && path.starts_with("/devtools/browser/")
                {
                    break (port.parse::<u16>()?, path.to_string());
                }
            }
            ensure!(
                start.elapsed() < Duration::from_secs(18) && chrome.0.try_wait()?.is_none(),
                "Chrome startup"
            );
            thread::sleep(Duration::from_millis(60));
        };
        let sock = TcpStream::connect(("127.0.0.1", port))?;
        sock.set_read_timeout(Some(Duration::from_secs(60)))?;
        sock.set_write_timeout(Some(Duration::from_secs(10)))?;
        let (wire, _) = client(format!("ws://127.0.0.1:{port}{path}"), sock)
            .map_err(|_| anyhow::anyhow!("test websocket handshake"))?;
        eprintln!("Chrome QA {width}x{height}");
        let mut p = Page {
            chrome,
            wire,
            session: None,
            counter: 0,
            origin: url.into(),
            files: vec![],
            posts: vec![],
        };
        let list = p.call("Target.getTargets", json!({}))?;
        let blank = list["targetInfos"]
            .as_array()
            .context("target list")?
            .iter()
            .find(|row| row["type"] == "page" && row["url"] == "about:blank")
            .context("isolated page")?;
        p.attach(
            blank["targetId"].as_str().context("tab id")?,
            width,
            height,
            mobile,
        )?;
        if file {
            p.call(
                "Network.emulateNetworkConditions",
                json!({"offline":true,"latency":0,"downloadThroughput":-1,"uploadThroughput":-1}),
            )?;
        } else {
            p.call(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source":r#"
                if (!localStorage.getItem('km.mioModel')) {
                    const old = '{"version":1,"choice":{"top":"school","eyeL":"wink"}}';
                    localStorage.setItem('km.mioModel',old);
                    localStorage.setItem('km.mioWardrobe',old);
                    localStorage.setItem('km.mioStage','1');
                    localStorage.setItem('km.mode','muse');
                }
            "#}),
            )?;
        }
        let result = p.call("Page.navigate", json!({"url":url}))?;
        ensure!(result["errorText"].is_null(), "navigation failed");
        if let Err(e) = p.until(ready) {
            if let Ok(status)=p.eval("[document.readyState,document.title,document.getElementById('hMioStageMode')?.textContent,document.getElementById('hMio3d')?.stats?.frame]"){eprintln!("UI status {status}");}
            return Err(e);
        }
        Ok(p)
    }
    fn event(&mut self, evt: &Value) -> Result<()> {
        let param = &evt["params"];
        match evt["method"].as_str() {
            Some("Runtime.exceptionThrown") => {
                let x = &param["exceptionDetails"];
                bail!(
                    "browser exception at {}:{} {}",
                    x["lineNumber"],
                    x["columnNumber"],
                    x["exception"]["description"]
                        .as_str()
                        .unwrap_or("unknown")
                        .chars()
                        .take(130)
                        .collect::<String>()
                );
            }
            Some("Network.requestWillBeSent") => {
                let req = &param["request"];
                let url = req["url"].as_str().context("request URL")?;
                if url.starts_with("data:") || url.starts_with("blob:") {
                    return Ok(());
                }
                ensure!(
                    url.starts_with(&self.origin),
                    "unexpected external browser request"
                );
                let path = format!(
                    "/{}",
                    url[self.origin.len()..]
                        .split('?')
                        .next()
                        .unwrap_or_default()
                );
                if req["method"] == "POST" {
                    self.posts.push(path.clone());
                }
                self.files.push(path);
            }
            Some("Page.javascriptDialogOpening") => bail!("unexpected browser dialog"),
            _ => {}
        }
        Ok(())
    }
    pub fn call(&mut self, cmd: &str, params: Value) -> Result<Value> {
        self.counter += 1;
        if std::env::var_os("MIO_UI_TRACE").is_some()
            && (cmd != "Runtime.evaluate" || self.counter.is_multiple_of(50))
        {
            eprintln!("QA {} {cmd}", self.counter);
        }
        let awaited = self.counter;
        let mut meta = json!({"id":self.counter,"method":cmd,"params":params});
        if let Some(id) = &self.session {
            meta["sessionId"] = json!(id);
        }
        self.wire.send(Message::Text(meta.to_string().into()))?;
        let start = Instant::now();
        loop {
            ensure!(
                start.elapsed() < Duration::from_secs(65),
                "browser timeout {cmd}"
            );
            let msg = self.wire.read()?;
            let Message::Text(t) = msg else {
                continue;
            };
            let mut record: Value = serde_json::from_str(&t)?;
            if record["id"] == awaited {
                ensure!(
                    record.get("error").is_none(),
                    "CDP {cmd} failed {}",
                    record["error"]["message"]
                );
                return Ok(record["result"].take());
            }
            if let Some(session) = record["sessionId"].as_str()
                && self.session.as_deref() == Some(session)
            {
                self.event(&record)?;
            }
        }
    }
    pub fn eval(&mut self, expr: &str) -> Result<Value> {
        let mut v = self.call(
            "Runtime.evaluate",
            json!({"expression":expr,"returnByValue":true,"userGesture":true,"awaitPromise":true}),
        )?;
        ensure!(
            v.get("exceptionDetails").is_none(),
            "QA expression failed {:?} ({})",
            expr.chars().take(86).collect::<String>(),
            v["exceptionDetails"]["text"]
        );
        Ok(v["result"]["value"].take())
    }
    pub fn until(&mut self, condition: &str) -> Result<()> {
        let start = Instant::now();
        while self.eval(&format!("Boolean({condition})"))? != true {
            ensure!(
                start.elapsed() < Duration::from_secs(32),
                "UI timeout at {condition}"
            );
            thread::sleep(Duration::from_millis(85));
        }
        Ok(())
    }
    pub fn click(&mut self, selector: &str) -> Result<()> {
        let hit_test = format!(
            r#"(()=>{{
            const b=document.querySelector({});
            if(!b||b.disabled)return null;
            b.scrollIntoView({{block:'nearest',inline:'nearest'}});
            const r=b.getBoundingClientRect(),x=r.x+r.width/2,y=r.y+r.height/2;
            const target=document.elementFromPoint(x,y);
            return {{x,y,ok: r.width>0 && r.height>0 && !!target && b.contains(target)}};
        }})()"#,
            json!(selector)
        );
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut prev = Value::Null;
        let info = loop {
            let info = self.eval(&hit_test)?;
            if info["ok"] == true && info == prev {
                break info;
            }
            ensure!(
                Instant::now() < deadline,
                "unreachable button {selector} {info}"
            );
            prev = info;
            thread::sleep(Duration::from_millis(50));
        };
        for (typ, buttons) in [("mousePressed", 1), ("mouseReleased", 0)] {
            self.call(
                "Input.dispatchMouseEvent",
                json!({"type":typ,"x":info["x"],"y":info["y"],
                "button":"left","buttons":buttons,"clickCount":1}),
            )?;
        }
        Ok(())
    }
    pub fn fill(&mut self, selector: &str, text: &str) -> Result<()> {
        self.eval(&format!(r#"(()=>{{const el=document.querySelector({});el.focus();el.value={};el.dispatchEvent(new Event("input",{{bubbles:true}}));}})()"#,json!(selector),json!(text)))?;
        Ok(())
    }
    pub fn screenshot(&mut self, dest: &Path) -> Result<()> {
        let v = self.call(
            "Page.captureScreenshot",
            json!({"format":"png","fromSurface":true}),
        )?;
        let data = STANDARD.decode(v["data"].as_str().context("screenshot")?)?;
        ensure!(
            data.starts_with(b"\x89PNG") && data.len() > 25000,
            "blank screenshot"
        );
        fs::write(dest, data)?;
        Ok(())
    }
}
