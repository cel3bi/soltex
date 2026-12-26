//! Messages to the owner. Apart from the owner's own Discord bot, this is the only network traffic Vigil ever makes: a short
//! message to their own alert link (a Discord webhook, an ntfy topic, or anything else that takes a POST over https), sometimes with
//! a photo or video from the camera. Nothing is sent without a link.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use serde_json::json;

use crate::config::{AlertPing, VigilConfig};
use crate::crypto;
use crate::home::Home;
use crate::http::{Address, Body, Failure, Request, Response};

/// 9.5 MB: free Discord takes 10 MB for each message.
const DISCORD_MOST: u64 = 9_961_472;
/// What ntfy.sh takes.
const NTFY_MOST: u64 = 15 * 1024 * 1024;
const MESSAGE_LIMIT: Duration = Duration::from_secs(8);
const UPLOAD_LIMIT: Duration = Duration::from_secs(60);

/// How a request goes out. A test looks at it instead.
pub(crate) type Web = Arc<dyn Fn(Request<'_>, Duration) -> Result<Response, Failure> + Send + Sync>;

pub(crate) fn internet() -> Web {
    Arc::new(|request, limit| crate::http::send(request, limit, None))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Discord,
    Ntfy,
    Other,
}

impl Kind {
    fn of(address: &Address) -> Self {
        let is = |domain: &str| address.host == domain || address.host.ends_with(&format!(".{domain}"));
        if (is("discord.com") || is("discordapp.com")) && address.path.contains("/webhooks/") {
            Self::Discord
        } else if address.host.contains("ntfy") {
            Self::Ntfy
        } else {
            Self::Other
        }
    }

    fn most(self) -> (u64, &'static str) {
        if self == Self::Discord { (DISCORD_MOST, "Discord") } else { (NTFY_MOST, "Ntfy") }
    }
}

/// Is this a Discord webhook link, and nothing else?
pub fn is_discord_link(text: &str) -> bool {
    fn webhook(text: &str) -> Option<()> {
        let rest = text.strip_prefix("https://")?;
        let rest = rest.strip_prefix("ptb.").or_else(|| rest.strip_prefix("canary.")).unwrap_or(rest);
        let rest = rest.strip_prefix("discord.com/api/").or_else(|| rest.strip_prefix("discordapp.com/api/"))?;
        let number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        let rest = match rest.split_once('/') {
            Some((version, after)) if version.strip_prefix('v').is_some_and(number) => after,
            _ => rest,
        };
        let (id, token) = rest.strip_prefix("webhooks/")?.split_once('/')?;
        let token = token.strip_suffix('/').unwrap_or(token);
        (number(id) && !token.is_empty() && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')).then_some(())
    }
    let text = text.trim();
    text.len() < 300 && webhook(text).is_some()
}

/// Can alerts go to this? It takes an https address.
pub fn is_alert_link(text: &str) -> bool {
    Address::parse(text).is_some_and(|address| address.secure)
}

/// Enough of a link to recognize, and no more: anyone who has all of it can post there.
pub fn mask_link(link: &str) -> String {
    const HIDDEN: &str = "••••••••";
    if is_discord_link(link) {
        return format!("https://discord.com/api/webhooks/{HIDDEN}");
    }
    Address::parse(link).map_or_else(|| HIDDEN.into(), |address| format!("https://{}/{HIDDEN}", address.host))
}

/// Sends a message to the owner's link, to see that it works. Slow: call from a worker thread.
pub fn send_test_alert(home: &Home, config: &VigilConfig) -> bool {
    Alerts::new(home, config, Some(internet())).send("Test", "Alerts are working.", false).wait(Duration::from_secs(20))
}

/// Sends to one owner's link. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Alerts(Arc<Inner>);

struct Inner {
    home: Home,
    /// Without one it only says in the log what it would have sent.
    web: Option<Web>,
    address: Option<Address>,
    name: String,
    ping: AlertPing,
}

/// A message on its way.
pub(crate) struct Sending(Option<Receiver<bool>>);

impl Sending {
    pub(crate) fn nothing() -> Self {
        Self(None)
    }

    /// True once it has arrived. False if it didn't, or not within the time.
    pub(crate) fn wait(&self, limit: Duration) -> bool {
        self.0.as_ref().is_some_and(|done| done.recv_timeout(limit).unwrap_or(false))
    }
}

struct Message {
    title: String,
    text: String,
    urgent: bool,
}

impl Alerts {
    pub(crate) fn new(home: &Home, config: &VigilConfig, web: Option<Web>) -> Self {
        let address = config.alert_url().as_deref().and_then(Address::parse).filter(|address| address.secure);
        let name = config.alert_name.clone().unwrap_or_else(|| format!("Vigil on {}", computer_name()));
        Self(Arc::new(Inner { home: home.clone(), web, address, name, ping: config.alert_ping }))
    }

    /// Nowhere to send anything.
    pub(crate) fn none(home: &Home) -> Self {
        Self(Arc::new(Inner { home: home.clone(), web: None, address: None, name: String::new(), ping: AlertPing::Nobody }))
    }

    /// Is there somewhere to send to?
    pub(crate) fn on(&self) -> bool {
        self.0.address.is_some()
    }

    pub(crate) fn send(&self, title: &str, text: &str, urgent: bool) -> Sending {
        self.spawn(title, text, urgent, None)
    }

    /// With the file attached, if the link is Discord's or ntfy's. Anything else, a missing file, one that's too big or an upload
    /// that fails: the message goes alone.
    pub(crate) fn send_file(&self, title: &str, text: &str, file: &Path, urgent: bool) -> Sending {
        self.spawn(title, text, urgent, Some(file.to_owned()))
    }

    fn spawn(&self, title: &str, text: &str, urgent: bool, file: Option<PathBuf>) -> Sending {
        let Some(address) = self.0.address.clone() else { return Sending::nothing() };
        let Some(web) = self.0.web.clone() else {
            self.0.home.log(format!("TEST: alert '{title}' not sent."));
            return Sending::nothing();
        };
        let message = Message { title: title.into(), text: text.into(), urgent };
        let (done, waiting) = channel();
        let inner = self.0.clone();
        let _ = crate::crew::call(move || {
            let _ = done.send(inner.deliver(&*web, &address, message, file.as_deref()));
        });
        Sending(Some(waiting))
    }
}

impl Inner {
    fn deliver(&self, web: &WebCall, address: &Address, mut message: Message, file: Option<&Path>) -> bool {
        let kind = Kind::of(address);
        if let Some(file) = file.filter(|_| kind != Kind::Other) {
            match self.upload(web, address, kind, &message, file) {
                Ok(()) => return true,
                Err(Some(why)) => message.text = format!("{}\n({why})", message.text),
                Err(None) => {}
            }
        }
        let title = self.title(&message);
        let mut headers = Vec::new();
        let body = match kind {
            Kind::Discord => {
                headers.push(JSON);
                self.discord(&message)
            }
            Kind::Ntfy => {
                headers.push(("Content-Type", "text/plain; charset=utf-8".to_owned()));
                headers.push(("Title", header(&title)));
                ntfy(&mut headers, message.urgent);
                message.text.clone()
            }
            Kind::Other => {
                headers.push(JSON);
                json!({ "title": title, "message": message.text }).to_string()
            }
        };
        let request =
            Request { method: "POST", address, headers: owned(headers), agent: None, body: Body::Bytes(body.into_bytes()), follow: true };
        match web(request, MESSAGE_LIMIT) {
            Ok(response) => {
                self.home.log(format!("Alert '{}' sent: {}.", message.title, response.status));
                response.is_fine()
            }
            Err(failure) => {
                self.home.log(format!("Alert '{}' failed: {failure}.", message.title));
                false
            }
        }
    }

    /// `Err` has what to add to the message that goes without it, if anything.
    fn upload(&self, web: &WebCall, address: &Address, kind: Kind, message: &Message, path: &Path) -> Result<(), Option<String>> {
        let what = if has_type(path, "mp4") { "video" } else { "file" };
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let file = File::open(path).map_err(|_| None)?;
        let size = file.metadata().map_err(|_| None)?.len();
        let (most, whose) = kind.most();
        if size > most {
            let mb = size as f64 / 1_048_576.0;
            self.home.log(format!("Alert '{}': {name} is {mb:.1} MB, too big for {whose}; sending text only.", message.title));
            return Err(Some(format!("{what} too big to attach: {mb:.1} MB, saved on the PC")));
        }
        let mut headers = Vec::new();
        let (method, body) = if kind == Kind::Discord {
            let mut edge = [0; 12];
            crypto::random(&mut edge).map_err(|_| None)?;
            let edge = format!("vigil-{}", crypto::hex(&edge));
            headers.push(("Content-Type", format!("multipart/form-data; boundary={edge}")));
            let before = format!(
                "--{edge}\r\nContent-Disposition: form-data; name=\"payload_json\"\r\nContent-Type: application/json; charset=utf-8\r\n\r\n{}\r\n\
                 --{edge}\r\nContent-Disposition: form-data; name=\"files[0]\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
                self.discord(message),
                name.replace(['"', '\r', '\n'], "_"),
                content_type(path),
            );
            ("POST", Body::File { before: before.into_bytes(), file, size, after: format!("\r\n--{edge}--\r\n").into_bytes() })
        } else {
            headers.push(("Content-Type", content_type(path).to_owned()));
            headers.push(("Filename", header(&name)));
            headers.push(("Title", header(&self.title(message))));
            headers.push(("Message", header(&message.text)));
            ntfy(&mut headers, message.urgent);
            ("PUT", Body::File { before: Vec::new(), file, size, after: Vec::new() })
        };
        match web(Request { method, address, headers: owned(headers), agent: None, body, follow: true }, UPLOAD_LIMIT) {
            Ok(response) => {
                self.home.log(format!("Alert '{}' with {name} ({} KB) sent: {}.", message.title, size / 1024, response.status));
                if response.is_fine() {
                    return Ok(());
                }
            }
            Err(failure) => self.home.log(format!("Alert '{}' with {name} failed: {failure}.", message.title)),
        }
        Err(Some(format!("{what} didn't upload; saved on the PC")))
    }

    fn title(&self, message: &Message) -> String {
        format!("{}: {}", self.name, message.title)
    }

    /// Only an urgent one pings anybody, and nothing in the words themselves ever does.
    fn discord(&self, message: &Message) -> String {
        let who = match self.ping {
            _ if !message.urgent => "",
            AlertPing::Everyone => "@everyone ",
            AlertPing::Here => "@here ",
            AlertPing::Nobody => "",
        };
        let parse: &[&str] = if who.is_empty() { &[] } else { &["everyone"] };
        let content = format!("{who}**{}**\n{}", self.title(message), message.text);
        json!({ "username": "Vigil", "content": content, "allowed_mentions": { "parse": parse } }).to_string()
    }
}

type WebCall = dyn Fn(Request<'_>, Duration) -> Result<Response, Failure> + Send + Sync;

const JSON: (&str, String) = ("Content-Type", String::new());

/// Constants can't own text, so an empty one stands for JSON.
fn owned(headers: Vec<(&'static str, String)>) -> Vec<(&'static str, String)> {
    headers
        .into_iter()
        .map(|(name, value)| (name, if value.is_empty() { "application/json; charset=utf-8".into() } else { value }))
        .collect()
}

fn ntfy(headers: &mut Vec<(&'static str, String)>, urgent: bool) {
    headers.push(("Priority", if urgent { "urgent" } else { "default" }.into()));
    headers.push(("Tags", if urgent { "rotating_light" } else { "lock" }.into()));
}

fn has_type(path: &Path, kind: &str) -> bool {
    path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case(kind))
}

fn content_type(path: &Path) -> &'static str {
    if has_type(path, "jpg") || has_type(path, "jpeg") {
        "image/jpeg"
    } else if has_type(path, "png") {
        "image/png"
    } else if has_type(path, "mp4") {
        "video/mp4"
    } else {
        "application/octet-stream"
    }
}

/// A header is one line of ASCII. ntfy turns `\n` back into a line break, and decodes RFC 2047 for the rest.
fn header(value: &str) -> String {
    let value = value.replace("\r\n", "\n").replace('\n', "\\n");
    if value.bytes().all(|b| (0x20..0x7F).contains(&b)) { value } else { format!("=?UTF-8?B?{}?=", crypto::to_base64(value.as_bytes())) }
}

fn computer_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "this PC".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;
    use std::io::Read;
    use std::sync::Mutex;

    const HOOK: &str = "https://discord.com/api/webhooks/1/abc";

    #[test]
    fn discord_links() {
        for (text, fine) in [
            ("https://discord.com/api/webhooks/123456789/AbC-d_e", true),
            ("  https://discord.com/api/webhooks/1/a\n", true),
            ("https://ptb.discord.com/api/webhooks/1/a", true),
            ("https://canary.discord.com/api/v10/webhooks/1/a/", true),
            ("https://discordapp.com/api/webhooks/1/a", true),
            ("http://discord.com/api/webhooks/1/a", false),
            ("https://discord.com/api/webhooks/1", false),
            ("https://discord.com/api/webhooks/x/a", false),
            ("https://discord.com.example.com/api/webhooks/1/a", false),
            ("https://discord.com/api/webhooks/1/a and more", false),
            ("https://discord.gg/abc", false),
            ("", false),
        ] {
            assert_eq!(is_discord_link(text), fine, "{text}");
        }
        assert!(!is_discord_link(&format!("https://discord.com/api/webhooks/1/{}", "a".repeat(300))));
    }

    #[test]
    fn a_link_is_shown_without_its_secret() {
        assert_eq!(mask_link("https://discord.com/api/webhooks/123/secret"), "https://discord.com/api/webhooks/••••••••");
        assert_eq!(mask_link("https://ntfy.sh/my-topic"), "https://ntfy.sh/••••••••");
        assert_eq!(mask_link("secret"), "••••••••");
        assert!(is_alert_link("https://ntfy.sh/my-topic") && !is_alert_link("http://ntfy.sh/my-topic") && !is_alert_link("ntfy.sh"));
    }

    struct Sent {
        method: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl Sent {
        fn header(&self, name: &str) -> &str {
            self.headers.iter().find(|(key, _)| key == name).map_or("", |(_, value)| value)
        }
    }

    /// Sends one alert to a pretend web that answers with these, and says what went out.
    fn send(link: &str, ping: AlertPing, file: Option<&Path>, urgent: bool, answers: &[u16]) -> (bool, Vec<Sent>, String) {
        let home = Scratch::new();
        let mut config = VigilConfig { alert_name: Some("Desk".into()), alert_ping: ping, ..Default::default() };
        config.set_alert_url(Some(link)).unwrap();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let (theirs, answers) = (sent.clone(), answers.to_vec());
        let web: Web = Arc::new(move |request, _| {
            let body = match request.body {
                Body::Nothing => Vec::new(),
                Body::Bytes(bytes) => bytes,
                Body::File { mut before, mut file, after, .. } => {
                    file.read_to_end(&mut before).unwrap();
                    before.extend(after);
                    before
                }
            };
            let mut sent = theirs.lock().unwrap();
            sent.push(Sent {
                method: request.method.into(),
                headers: request.headers.into_iter().map(|(name, value)| (name.to_owned(), value)).collect(),
                body: String::from_utf8_lossy(&body).into_owned(),
            });
            match answers[sent.len() - 1] {
                0 => Err(Failure::TimedOut),
                status => Ok(Response { status, body: Vec::new() }),
            }
        });
        let alerts = Alerts::new(&home, &config, Some(web));
        let sending = match file {
            Some(file) => alerts.send_file("Wrong PIN", "Hi @everyone", file, urgent),
            None => alerts.send("Wrong PIN", "Hi @everyone", urgent),
        };
        let arrived = sending.wait(Duration::from_secs(10));
        let sent = std::mem::take(&mut *sent.lock().unwrap());
        (arrived, sent, home.log_text())
    }

    #[test]
    fn only_an_urgent_one_pings_and_never_because_of_its_words() {
        let (arrived, sent, log) = send(HOOK, AlertPing::Everyone, None, true, &[204]);
        assert!(arrived && log.contains("Alert 'Wrong PIN' sent: 204.") && !log.contains("webhooks"));
        let body: serde_json::Value = serde_json::from_str(&sent[0].body).unwrap();
        assert_eq!(body["content"], "@everyone **Desk: Wrong PIN**\nHi @everyone");
        assert_eq!(body["allowed_mentions"]["parse"], json!(["everyone"]));
        for (ping, urgent) in [(AlertPing::Everyone, false), (AlertPing::Nobody, true)] {
            let (_, sent, _) = send(HOOK, ping, None, urgent, &[204]);
            let body: serde_json::Value = serde_json::from_str(&sent[0].body).unwrap();
            assert_eq!(body["content"], "**Desk: Wrong PIN**\nHi @everyone");
            assert_eq!(body["allowed_mentions"]["parse"], json!([]));
        }
    }

    #[test]
    fn ntfy_and_anything_else() {
        let (_, sent, _) = send("https://ntfy.sh/topic", AlertPing::Nobody, None, true, &[200]);
        assert_eq!(
            (sent[0].header("Title"), sent[0].header("Priority"), sent[0].body.as_str()),
            ("Desk: Wrong PIN", "urgent", "Hi @everyone")
        );
        let (_, sent, _) = send("https://example.com/hook", AlertPing::Everyone, None, true, &[200]);
        assert_eq!(sent[0].body, r#"{"message":"Hi @everyone","title":"Desk: Wrong PIN"}"#);
        assert_eq!(sent[0].header("Content-Type"), "application/json; charset=utf-8");
        assert_eq!(header("a\r\nb"), "a\\nb");
        assert_eq!(header("ö"), "=?UTF-8?B?w7Y=?=");
    }

    #[test]
    fn a_file_goes_along_or_the_message_goes_alone() {
        let home = Scratch::new();
        let photo = home.folder().join("a.jpg");
        std::fs::write(&photo, "JPEG").unwrap();
        let (arrived, sent, log) = send(HOOK, AlertPing::Nobody, Some(&photo), true, &[200]);
        assert!(arrived && sent.len() == 1 && log.contains("with a.jpg (0 KB) sent: 200."));
        assert!(sent[0].body.contains("name=\"files[0]\"; filename=\"a.jpg\"\r\nContent-Type: image/jpeg\r\n\r\nJPEG\r\n--"));

        let (_, sent, _) = send("https://ntfy.sh/t", AlertPing::Nobody, Some(&photo), true, &[200]);
        assert_eq!(
            (sent[0].method.as_str(), sent[0].header("Filename"), sent[0].header("Message"), sent[0].body.as_str()),
            ("PUT", "a.jpg", "Hi @everyone", "JPEG")
        );

        // An upload that fails, one that never answers, a file that's gone, and a link that takes no files.
        for (link, file, answers, count) in [
            (HOOK, photo.clone(), &[500, 200][..], 2),
            (HOOK, photo.clone(), &[0, 200], 2),
            (HOOK, home.folder().join("gone.jpg"), &[200], 1),
            ("https://example.com/", photo.clone(), &[200], 1),
        ] {
            let (arrived, sent, _) = send(link, AlertPing::Nobody, Some(&file), true, answers);
            assert!(arrived);
            assert_eq!(sent.len(), count);
            assert_eq!(sent[count - 1].body.contains("(file didn't upload; saved on the PC)"), count == 2);
        }
    }

    #[test]
    fn a_video_that_is_too_big_stays_here() {
        let home = Scratch::new();
        let video = home.folder().join("a.mp4");
        File::create(&video).unwrap().set_len(DISCORD_MOST + 1).unwrap();
        let (arrived, sent, _) = send(HOOK, AlertPing::Nobody, Some(&video), true, &[200]);
        assert!(arrived && sent.len() == 1);
        assert!(sent[0].body.contains("(video too big to attach: 9.5 MB, saved on the PC)"));
    }

    #[test]
    fn nothing_goes_anywhere_without_a_link_over_https() {
        let home = Scratch::new();
        let web: Web = Arc::new(|_, _| panic!("nothing may be sent"));
        for link in [None, Some("http://example.com/hook"), Some("nonsense")] {
            let mut config = VigilConfig::default();
            config.set_alert_url(link).unwrap();
            let alerts = Alerts::new(&home, &config, Some(web.clone()));
            assert!(!alerts.on() && !alerts.send("Test", "x", true).wait(Duration::from_secs(1)));
        }
    }
}
