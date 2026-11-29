use std::{path::PathBuf, time::Duration};

use anyhow::{Context, Result, ensure};
use async_channel::{Receiver, Sender};
use futures_lite::future;
use serde_json::{Value, json};
use thirtyfour::prelude::*;

pub const TOOL: &str = "promptato_browser";
const TIMEOUT: Duration = Duration::from_secs(20);

pub fn spec() -> Value {
    json!([{
        "type": "function", "name": TOOL,
        "description": "Control Chrome. List or select tabs, navigate to HTTP(S) pages, inspect visible text and controls, click or type using a CSS selector, or capture a screenshot.",
        "inputSchema": {
            "type": "object", "additionalProperties": false,
            "properties": {
                "action": {"enum": ["navigate", "inspect", "click", "type", "screenshot", "tabs", "select_tab"]},
                "url": {"type": "string"},
                "selector": {"type": "string"},
                "text": {"type": "string"},
                "tab": {"type": "string"}
            },
            "required": ["action"]
        }
    }])
}

pub fn error(message: impl std::fmt::Display) -> Value {
    json!({"success":false,"contentItems":[{"type":"inputText","text":message.to_string()}]})
}

pub struct Browser {
    profile: PathBuf,
    jobs: Option<Sender<Job>>,
    responses: Sender<(Value, Value)>,
    pending: Vec<(Value, Sender<()>)>,
    enabled: bool,
}

struct Job {
    id: Value,
    arguments: Value,
    cancel: Receiver<()>,
}

impl Browser {
    pub fn new(profile: PathBuf, responses: Sender<(Value, Value)>) -> Self {
        let enabled = !profile.join("browser-disabled").exists();
        Self { profile, jobs: None, responses, pending: Vec::new(), enabled }
    }

    pub const fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) -> Result<()> {
        let setting = self.profile.join("browser-disabled");
        if enabled {
            match std::fs::remove_file(setting) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(error.into());
                }
                _ => {}
            }
        } else {
            std::fs::File::create(setting)?;
        }
        self.enabled = enabled;
        Ok(())
    }

    pub fn submit(&mut self, id: Value, arguments: Value) -> Result<()> {
        ensure!(self.pending.is_empty(), "Chrome is busy with another browser action");
        if self.jobs.as_ref().is_none_or(Sender::is_closed) {
            let (send, jobs) = async_channel::bounded(1);
            let profile = self.profile.join("chrome");
            let responses = self.responses.clone();
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            std::thread::Builder::new().name("promptato-browser".into()).spawn(move || {
                runtime.block_on(run(profile, &jobs, &responses));
            })?;
            self.jobs = Some(send);
        }
        let (cancel, cancelled) = async_channel::bounded(1);
        self.jobs
            .as_ref()
            .context("Browser worker unavailable")?
            .try_send(Job { id: id.clone(), arguments, cancel: cancelled })
            .map_err(|_| anyhow::anyhow!("The browser is busy. Try again."))?;
        self.pending.push((id, cancel));
        Ok(())
    }

    pub fn complete(&mut self, id: &Value) -> bool {
        let Some(index) = self.pending.iter().position(|(pending, _)| pending == id) else {
            return false;
        };
        self.pending.swap_remove(index);
        true
    }

    pub fn cancel(&mut self) -> Vec<Value> {
        self.pending
            .drain(..)
            .map(|(id, cancel)| {
                cancel.close();
                id
            })
            .collect()
    }
}

async fn run(profile: PathBuf, jobs: &Receiver<Job>, responses: &Sender<(Value, Value)>) {
    let mut driver = None;
    while let Ok(job) = jobs.recv().await {
        let result = future::race(
            async {
                tokio::time::timeout(TIMEOUT, execute(&profile, &mut driver, &job.arguments))
                    .await
                    .context("Browser action timed out")?
            },
            async {
                let _ = job.cancel.recv().await;
                anyhow::bail!("Browser action cancelled")
            },
        )
        .await;
        let result = match result {
            Ok(content) => json!({"success":true,"contentItems":[content]}),
            Err(failure) => error(failure),
        };
        if responses.send((job.id, result)).await.is_err() {
            break;
        }
    }
    if let Some(driver) = driver {
        let _ = tokio::time::timeout(TIMEOUT, driver.quit()).await;
    }
}

async fn execute(
    profile: &std::path::Path,
    driver: &mut Option<WebDriver>,
    args: &Value,
) -> Result<Value> {
    let action = argument(args, "action")?;
    let url = (action == "navigate").then(|| navigation_url(args)).transpose()?;
    let driver = match driver {
        Some(driver) => driver,
        slot => slot.insert(open_chrome(profile).await?),
    };
    let text = match action {
        "tabs" => tabs(driver).await?,
        "select_tab" => {
            driver.switch_to_window(WindowHandle::from(argument(args, "tab")?)).await?;
            format!("Selected {}", driver.current_url().await?)
        }
        "navigate" => {
            driver.goto(url.context("Missing URL")?.as_str()).await?;
            format!("Opened {}", driver.current_url().await?)
        }
        "inspect" => {
            let view = driver.execute(r"
                return {
                    url: location.href, title: document.title,
                    text: (document.body?.innerText || '').slice(0, 12000),
                    controls: [...document.querySelectorAll('a,button,input,textarea,select,[role=button]')]
                        .filter(e => e.getClientRects().length && getComputedStyle(e).visibility === 'visible')
                        .slice(0, 80).map(e => ({
                            tag: e.localName, id: e.id, name: e.getAttribute('name'),
                            label: (e.getAttribute('aria-label') || e.innerText || e.getAttribute('placeholder') || '').slice(0, 200)
                        }))
                };", Vec::new()).await?;
            view.json().to_string()
        }
        "click" => {
            driver.find(By::Css(argument(args, "selector")?)).await?.click().await?;
            "Clicked the element.".into()
        }
        "type" => {
            let element = driver.find(By::Css(argument(args, "selector")?)).await?;
            ensure!(
                element.attr("type").await?.as_deref() != Some("file"),
                "File uploads are unavailable"
            );
            element.send_keys(argument(args, "text")?).await?;
            "Typed into the element.".into()
        }
        "screenshot" => {
            let image = driver.screenshot_as_png_base64().await?;
            return Ok(
                json!({"type":"inputImage","imageUrl":format!("data:image/png;base64,{image}")}),
            );
        }
        _ => anyhow::bail!("Unknown browser action"),
    };
    Ok(json!({"type":"inputText","text":text}))
}

fn navigation_url(args: &Value) -> Result<url::Url> {
    let url = url::Url::parse(argument(args, "url")?)?;
    ensure!(matches!(url.scheme(), "http" | "https"), "Only HTTP and HTTPS pages can be opened");
    Ok(url)
}

async fn tabs(driver: &WebDriver) -> Result<String> {
    let active = driver.window().await?;
    let mut tabs = Vec::new();
    for tab in driver.windows().await? {
        driver.switch_to_window(tab.clone()).await?;
        let title = driver.title().await.ok();
        let url = driver.current_url().await.ok().map(|url| url.to_string());
        tabs.push(json!({"id":tab.to_string(),"title":title,"url":url,"selected":tab == active}));
    }
    driver.switch_to_window(active).await?;
    Ok(serde_json::to_string(&tabs)?)
}

async fn open_chrome(profile: &std::path::Path) -> Result<WebDriver> {
    let mut caps = DesiredCapabilities::chrome();
    if let Some(port) = running_chrome_port() {
        caps.set_debugger_address(&format!("127.0.0.1:{port}"))?;
        let driver = WebDriver::managed(caps).await.context(
            "Could not connect to running Chrome. Check Chrome’s remote debugging permission.",
        )?;
        let tab = driver.windows().await?.into_iter().next().context("Chrome has no open tabs")?;
        driver.switch_to_window(tab).await?;
        return Ok(driver);
    }
    let profile = profile.to_str().context("Invalid Chrome profile path")?;
    caps.add_arg(&format!("--user-data-dir={profile}"))?;
    caps.add_arg("--no-first-run")?;
    WebDriver::managed(caps).await.context("Could not launch Chrome through ChromeDriver")
}

fn running_chrome_port() -> Option<u16> {
    #[cfg(target_os = "macos")]
    let root = dirs::data_dir()?.join("Google/Chrome");
    #[cfg(not(target_os = "macos"))]
    let root = dirs::config_dir()?.join("google-chrome");
    let endpoint = std::fs::read_to_string(root.join("DevToolsActivePort")).ok()?;
    let (port, path) = endpoint.split_once('\n')?;
    let port = port.parse::<u16>().ok().filter(|port| *port != 0)?;
    path.starts_with("/devtools/browser/").then_some(port)
}

fn argument<'a>(args: &'a Value, name: &str) -> Result<&'a str> {
    args[name].as_str().with_context(|| format!("Missing browser argument: {name}"))
}

#[cfg(test)]
mod tests {
    use super::{Browser, navigation_url};
    use anyhow::Result;
    use serde_json::json;

    #[test]
    fn browser_control_defaults_on_and_remembers_when_turned_off() -> Result<()> {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
        let path =
            std::env::temp_dir().join(format!("promptato-browser-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&path)?;
        let (responses, _receiver) = async_channel::unbounded();
        let mut browser = Browser::new(path.clone(), responses.clone());
        assert!(browser.enabled());
        browser.set_enabled(false)?;
        let mut reopened = Browser::new(path.clone(), responses.clone());
        assert!(!reopened.enabled());
        reopened.set_enabled(true)?;
        assert!(Browser::new(path.clone(), responses).enabled());
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn navigation_accepts_local_web_apps_and_rejects_file_urls() {
        assert!(navigation_url(&json!({"url":"http://127.0.0.1:8080"})).is_ok());
        assert!(navigation_url(&json!({"url":"file:///tmp/example"})).is_err());
    }
}
