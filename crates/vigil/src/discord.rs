//! The owner's own Discord bot. `/lock`, typed in their server, locks this PC, and `/status` says whether it is. There is no way to
//! unlock from Discord, and nothing else it can be told to do. Only admins can use it, and only in servers owned by whoever made
//! the bot: Discord lets anyone add a bot to their own server.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::home::Home;
use crate::http::{self, Address, Body, Failure, Incoming, Request, Response, Socket};
use crate::win::Event;

/// Where the owner makes a bot.
pub const PORTAL: &str = "https://discord.com/developers/applications";

const AGENT: &str = concat!("DiscordBot (", env!("CARGO_PKG_REPOSITORY"), ", 1.0)");
const LIMIT: Duration = Duration::from_secs(10);
/// The permission that makes someone an admin.
const ADMINISTRATOR: u64 = 0x8;
/// Makes an answer visible to nobody but whoever asked.
const EPHEMERAL: u32 = 64;

/// Where Discord is. Tests have a pretend one.
#[derive(Clone)]
pub(crate) struct Discord {
    api: String,
    gateway: String,
}

impl Discord {
    pub(crate) fn real() -> Self {
        Self { api: "https://discord.com/api/v10".into(), gateway: "wss://gateway.discord.gg/?v=10&encoding=json".into() }
    }
}

/// Checks the bot's token and gives it its two commands. Its application's id, or what went wrong. Slow: call from a worker thread.
pub fn set_up_bot(home: &Home, token: &str) -> Result<String, String> {
    set_up(home, &Discord::real(), token)
}

/// Where the owner adds the bot to their server.
pub fn invite_link(app: &str) -> String {
    format!("https://discord.com/oauth2/authorize?client_id={app}&scope=bot%20applications.commands&permissions=0")
}

pub(crate) fn set_up(home: &Home, discord: &Discord, token: &str) -> Result<String, String> {
    let token = token.trim();
    if token.len() < 50 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("That isn't a bot token. In Bot, click Reset Token, then Copy.".into());
    }
    let unreachable = |failure: Failure| {
        home.log(format!("Discord: {failure}"));
        "Couldn't reach Discord. Check your connection.".to_owned()
    };
    let me = discord.ask("GET", "/applications/@me", Some(token), None, None).map_err(unreachable)?;
    if me.status == 401 {
        return Err("Discord didn't take that token. Reset it and copy it again.".into());
    }
    if !me.is_fine() {
        return Err(format!("Discord said no ({}). Try again in a minute.", me.status));
    }
    let me = me.json().unwrap_or_default();
    let Some(app) = me["id"].as_str().filter(|id| is_id(id)) else {
        return Err("Discord's answer made no sense. Try again in a minute.".into());
    };
    let commands = json!([command("lock", "Lock the PC with Vigil"), command("status", "Is the PC locked?")]);
    let put = discord.ask("PUT", &format!("/applications/{app}/commands"), Some(token), Some(&commands), None).map_err(unreachable)?;
    if !put.is_fine() {
        return Err(format!("Discord didn't take the commands ({}). Try again in a minute.", put.status));
    }
    home.log("Discord: /lock and /status are set up.");
    Ok(app.to_owned())
}

fn command(name: &str, description: &str) -> Value {
    json!({
        "name": name,
        "type": 1,
        "description": description,
        "default_member_permissions": "0", // admins only, unless the server's owner says otherwise
        "contexts": [0],                   // in a server, not in DMs
        "integration_types": [0],          // only where the bot itself was added
    })
}

fn is_id(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

impl Discord {
    fn ask(&self, method: &str, path: &str, token: Option<&str>, body: Option<&Value>, stop: Option<&Event>) -> Result<Response, Failure> {
        let address = Address::parse(&format!("{}{path}", self.api)).ok_or(Failure::Address)?;
        let mut headers = Vec::new();
        if let Some(token) = token {
            headers.push(("Authorization", format!("Bot {token}")));
        }
        if body.is_some() {
            headers.push(("Content-Type", "application/json; charset=utf-8".into()));
        }
        let body = body.map_or(Body::Nothing, |body| Body::Bytes(body.to_string().into_bytes()));
        http::send(Request { method, address: &address, headers, agent: Some(AGENT), body, follow: false }, LIMIT, stop)
    }
}

/// What the bot can do here.
pub(crate) trait Commands: Send + Sync {
    /// Locks the PC, and says how that went, in a few words that only whoever asked sees.
    fn lock(&self, who: &str) -> String;
    /// Says whether it's locked.
    fn status(&self) -> String;
}

/// Why a connection ended.
enum End {
    Stopped,
    /// It got as far as being ready, or not.
    Dropped(bool),
    /// Discord won't have this bot. No use trying again.
    Refused(String),
}

/// Stays connected to Discord and waits for `/lock` and `/status`, until told to stop or Discord won't have the token.
pub(crate) fn listen(home: &Home, discord: &Discord, token: &str, commands: &Arc<dyn Commands>, stop: &Event) {
    let first = 2;
    let mut wait = first;
    loop {
        match session(home, discord, token, &**commands, stop) {
            Ok(End::Stopped) | Err(Failure::Stopped) => return,
            Ok(End::Refused(why)) => {
                home.log(format!("Discord: {why} Not listening for /lock any more."));
                return;
            }
            Ok(End::Dropped(true)) => wait = first,
            Ok(End::Dropped(false)) => {}
            Err(failure) => home.log(format!("Discord: {failure}; trying again.")),
        }
        if stop.handle().signaled(wait * 1000) {
            return;
        }
        wait = (wait * 2).min(300);
    }
}

const BAD_TOKEN: &str = "Discord didn't take the bot's token.";

/// One connection, until it drops.
fn session(home: &Home, discord: &Discord, token: &str, commands: &dyn Commands, stop: &Event) -> Result<End, Failure> {
    let me = discord.ask("GET", "/applications/@me", Some(token), None, Some(stop))?;
    if me.status == 401 {
        return Ok(End::Refused(BAD_TOKEN.into()));
    }
    if !me.is_fine() {
        return Err(Failure::Nonsense);
    }
    let mut bot = Bot { home, discord, token, commands, stop, makers: makers(&me.json()?)?, owners: HashMap::new() };

    let address = Address::parse(&discord.gateway).ok_or(Failure::Address)?;
    let mut socket = Socket::connect(&address, Some(AGENT), LIMIT, Some(stop))?;
    let Incoming::Message(hello) = socket.receive(Instant::now() + LIMIT, Some(stop))? else { return Err(Failure::Nonsense) };
    let hello: Value = serde_json::from_slice(&hello).map_err(|_| Failure::Nonsense)?;
    let every = hello["d"]["heartbeat_interval"].as_u64().filter(|&ms| hello["op"] == 10 && ms > 0).ok_or(Failure::Nonsense)?;
    let every = Duration::from_millis(every.clamp(1_000, 600_000));

    let identify = json!({ "token": token, "intents": 0, "properties": { "os": "windows", "browser": "Vigil", "device": "Vigil" } });
    socket.send(&json!({ "op": 2, "d": identify }).to_string(), LIMIT, Some(stop))?;
    let mut last: Option<u64> = None;
    let mut ready = false;
    // The first beat comes at a moment of its own, so that everyone who lost a connection at once doesn't beat at once.
    let mut roll = [0u8; 1];
    let _ = crate::crypto::random(&mut roll);
    let mut next_beat = Instant::now() + every.mul_f64(f64::from(roll[0]) / 256.0);
    // Discord answers each beat. When it doesn't, the connection is dead, even if nothing says so.
    let mut answered = true;
    loop {
        let message = match socket.receive(next_beat, Some(stop)) {
            Ok(Incoming::Message(message)) => message,
            Ok(Incoming::Quiet) => {
                if !answered {
                    return Ok(End::Dropped(ready));
                }
                socket.send(&json!({ "op": 1, "d": last }).to_string(), LIMIT, Some(stop))?;
                answered = false;
                next_beat = Instant::now() + every;
                continue;
            }
            Ok(Incoming::Closed(code)) => {
                return Ok(match code {
                    4004 => End::Refused(BAD_TOKEN.into()),
                    4010..=4014 => End::Refused(format!("Discord wouldn't connect the bot ({code}).")),
                    _ => End::Dropped(ready),
                });
            }
            Err(Failure::Stopped) => {
                socket.close();
                return Ok(End::Stopped);
            }
            // The network went, say. After a good connection that's no reason to wait longer.
            Err(failure) if ready => {
                home.log(format!("Discord: {failure}; trying again."));
                return Ok(End::Dropped(true));
            }
            Err(failure) => return Err(failure),
        };
        let message: Value = serde_json::from_slice(&message).map_err(|_| Failure::Nonsense)?;
        last = message["s"].as_u64().or(last);
        match message["op"].as_u64() {
            Some(0) if message["t"] == "READY" => {
                ready = true;
                home.log("Discord: listening for /lock and /status.");
            }
            Some(0) if message["t"] == "INTERACTION_CREATE" => bot.answer(&message["d"]),
            Some(1) => socket.send(&json!({ "op": 1, "d": last }).to_string(), LIMIT, Some(stop))?,
            Some(11) => answered = true,
            // Discord wants a new connection.
            Some(7 | 9) => {
                socket.close();
                return Ok(End::Dropped(ready));
            }
            _ => {}
        }
    }
}

/// Whoever made the bot: its owner, or everyone on the team that owns it.
fn makers(app: &Value) -> Result<HashSet<String>, Failure> {
    let team = app["team"]["members"].as_array().map(|members| members.iter().map(|member| &member["user"]["id"]).collect());
    let ids: Vec<&Value> = team.unwrap_or_else(|| vec![&app["owner"]["id"]]);
    let makers: HashSet<String> = ids.into_iter().filter_map(|id| id.as_str().map(str::to_owned)).collect();
    if makers.is_empty() { Err(Failure::Nonsense) } else { Ok(makers) }
}

struct Bot<'a> {
    home: &'a Home,
    discord: &'a Discord,
    token: &'a str,
    commands: &'a dyn Commands,
    stop: &'a Event,
    makers: HashSet<String>,
    /// Who owns each server someone asked from.
    owners: HashMap<String, String>,
}

impl Bot<'_> {
    /// Someone typed a command. Only `/lock` and `/status` exist, and only an admin of a server the bot's maker owns can use them.
    fn answer(&mut self, asked: &Value) {
        const APPLICATION_COMMAND: u64 = 2;
        let (Some(id), Some(reply)) = (asked["id"].as_str().filter(|id| is_id(id)), asked["token"].as_str()) else { return };
        if asked["type"].as_u64() != Some(APPLICATION_COMMAND) || !reply.bytes().all(|b| b.is_ascii_graphic() && b != b'/') {
            return;
        }
        let member = &asked["member"];
        let who = member["user"]["username"].as_str().unwrap_or("someone");
        let admin = member["permissions"].as_str().and_then(|bits| bits.parse::<u64>().ok()).is_some_and(|bits| bits & ADMINISTRATOR != 0);
        let name = asked["data"]["name"].as_str().unwrap_or_default();
        let answer = if !matches!(name, "lock" | "status") {
            "Vigil only knows /lock and /status.".to_owned()
        } else if !self.is_theirs(asked["guild_id"].as_str().unwrap_or_default()) {
            "This bot only works in its owner's servers.".to_owned()
        } else if !admin {
            "Only this server's admins can use Vigil.".to_owned()
        } else if name == "lock" {
            self.commands.lock(who)
        } else {
            self.commands.status()
        };
        let body = json!({ "type": 4, "data": { "content": answer, "flags": EPHEMERAL } });
        match self.discord.ask("POST", &format!("/interactions/{id}/{reply}/callback"), None, Some(&body), Some(self.stop)) {
            Ok(response) if !response.is_fine() => self.home.log(format!("Discord: answer not taken ({}).", response.status)),
            Ok(_) => {}
            Err(failure) => self.home.log(format!("Discord: answer not sent: {failure}")),
        }
    }

    /// Does whoever made the bot own this server?
    fn is_theirs(&mut self, server: &str) -> bool {
        if !is_id(server) {
            return false;
        }
        if !self.owners.contains_key(server) {
            match self.discord.ask("GET", &format!("/guilds/{server}"), Some(self.token), None, Some(self.stop)) {
                Ok(response) if response.is_fine() => {
                    if let Some(owner) = response.json().unwrap_or_default()["owner_id"].as_str() {
                        self.owners.insert(server.to_owned(), owner.to_owned());
                    }
                }
                Ok(_) => {}
                Err(failure) => self.home.log(format!("Discord: couldn't look up a server: {failure}")),
            }
        }
        self.owners.get(server).is_some_and(|owner| self.makers.contains(owner))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::scratch::Scratch;
    use crate::http::server::{Asked, Server};
    use std::sync::Mutex;

    const TOKEN: &str = "MTIzNDU2Nzg5MDEyMzQ1Njc4.GAbCdE.fake-token-that-is-long-enough-for-vigil";

    /// Discord, as far as Vigil's bot sees it, on this PC.
    fn pretend() -> (Server, Discord) {
        let server = Server::start(|asked: &Asked| {
            let known = asked.header("authorization") == format!("Bot {TOKEN}");
            let (status, answer) = match (asked.method.as_str(), asked.path.as_str()) {
                ("POST", path) if path.starts_with("/api/interactions/") => (204, ""),
                _ if !known => (401, r#"{"message":"401: Unauthorized"}"#),
                ("GET", "/api/applications/@me") => (200, r#"{"id":"424242","name":"Vigil","owner":{"id":"7"}}"#),
                ("GET", "/api/guilds/100") => (200, r#"{"id":"100","owner_id":"7"}"#), // the bot's maker's own server
                ("GET", "/api/guilds/200") => (200, r#"{"id":"200","owner_id":"8"}"#), // someone else added the bot to theirs
                ("PUT", "/api/applications/424242/commands") => (200, "[]"),
                _ => (404, "{}"),
            };
            (status, answer.to_owned())
        });
        let port = server.port;
        (server, Discord { api: format!("http://localhost:{port}/api"), gateway: format!("ws://localhost:{port}/gateway") })
    }

    /// The bot's next message of this kind, past any heartbeat it happened to send on its own.
    fn from_bot(server: &Server, op: u64) -> Value {
        loop {
            let message = server.said.recv_timeout(Duration::from_secs(20)).expect("the bot said nothing");
            let message: Value = serde_json::from_slice(&message).unwrap();
            if message["op"] == op {
                return message;
            }
        }
    }

    fn hello(server: &Server) -> Value {
        // The server takes the connection a moment before the bot can.
        let identify = {
            let until = Instant::now() + Duration::from_secs(20);
            while !server.is_connected() {
                assert!(Instant::now() < until, "the bot never came");
                std::thread::sleep(Duration::from_millis(10));
            }
            server.say(r#"{"op":10,"d":{"heartbeat_interval":41250}}"#);
            from_bot(server, 2)
        };
        server.say(r#"{"op":0,"t":"READY","s":1,"d":{"user":{"username":"Vigil"}}}"#);
        identify
    }

    #[derive(Default)]
    struct Pc {
        locks: Mutex<Vec<String>>,
        asked: Mutex<u32>,
    }

    impl Commands for Pc {
        fn lock(&self, who: &str) -> String {
            self.locks.lock().unwrap().push(who.into());
            "Locking it now.".into()
        }
        fn status(&self) -> String {
            *self.asked.lock().unwrap() += 1;
            "Not locked.".into()
        }
    }

    #[test]
    fn setting_it_up_checks_the_token_and_gives_the_bot_only_lock_and_status() {
        let (server, discord) = pretend();
        let home = Scratch::new();
        assert!(set_up(&home, &discord, "too short").is_err());
        assert!(set_up(&home, &discord, &TOKEN.replace("fake", "fale")).unwrap_err().contains("didn't take"));
        assert_eq!(set_up(&home, &discord, &format!(" {TOKEN}\n")).unwrap(), "424242");
        let put = std::iter::repeat_with(|| server.next()).find(|asked| asked.method == "PUT").unwrap();
        assert_eq!(
            (put.path.as_str(), put.header("authorization")),
            ("/api/applications/424242/commands", format!("Bot {TOKEN}").as_str())
        );
        assert!(put.header("user-agent").starts_with("DiscordBot (https://"));
        let commands: Value = serde_json::from_slice(&put.body).unwrap();
        let commands = commands.as_array().unwrap();
        assert_eq!(commands.iter().map(|c| c["name"].as_str().unwrap()).collect::<Vec<_>>(), ["lock", "status"]);
        for command in commands {
            assert_eq!(command["default_member_permissions"], "0"); // admins only
            assert_eq!(command["contexts"], json!([0])); // in a server, never in DMs
            assert_eq!(command["integration_types"], json!([0])); // only where the bot was added
        }
        assert!(invite_link("424242").contains("client_id=424242"));
        assert!(!home.log_text().contains("fake-token"));
    }

    #[test]
    fn only_an_admin_in_the_owners_server_can_lock_or_ask_and_nothing_else_can_be_asked() {
        let (server, discord) = pretend();
        let home = Scratch::new();
        let pc = Arc::new(Pc::default());
        let stop = Event::named(&home.name("stop"), true).unwrap();
        std::thread::scope(|scope| {
            let commands: Arc<dyn Commands> = pc.clone();
            let (stop, home) = (&stop, &home);
            let listening = scope.spawn(move || listen(home, &discord, TOKEN, &commands, stop));
            let identify = hello(&server);
            assert_eq!((&identify["d"]["token"], &identify["d"]["intents"]), (&json!(TOKEN), &json!(0))); // reads no messages

            let mut number = 0;
            let mut ask = |name: &str, admin: bool, server_id: &str| {
                number += 1;
                let id = number.to_string();
                let command = json!({ "op": 0, "t": "INTERACTION_CREATE", "s": 2, "d": {
                    "id": id, "token": format!("reply-{id}"), "type": 2, "guild_id": server_id, "data": { "name": name },
                    "member": { "permissions": if admin { "2147483656" } else { "1024" }, "user": { "username": "pat" } },
                } });
                server.say(&command.to_string());
                let answer = std::iter::repeat_with(|| server.next()).find(|asked| asked.method == "POST").unwrap();
                assert_eq!(
                    (answer.path.as_str(), answer.header("authorization")),
                    (format!("/api/interactions/{id}/reply-{id}/callback").as_str(), "")
                );
                let body: Value = serde_json::from_slice(&answer.body).unwrap();
                assert_eq!((&body["type"], &body["data"]["flags"]), (&json!(4), &json!(64))); // only whoever asked sees it
                body["data"]["content"].as_str().unwrap().to_owned()
            };
            assert_eq!(ask("lock", false, "100"), "Only this server's admins can use Vigil.");
            assert_eq!(ask("status", false, "100"), "Only this server's admins can use Vigil.");
            assert_eq!(ask("unlock", true, "100"), "Vigil only knows /lock and /status.");
            assert_eq!(ask("lock", true, "200"), "This bot only works in its owner's servers.");
            assert_eq!(ask("status", true, "300"), "This bot only works in its owner's servers.");
            assert!(pc.locks.lock().unwrap().is_empty() && *pc.asked.lock().unwrap() == 0);
            assert_eq!(ask("status", true, "100"), "Not locked.");
            assert!(pc.locks.lock().unwrap().is_empty() && *pc.asked.lock().unwrap() == 1);
            assert_eq!(ask("lock", true, "100"), "Locking it now.");
            assert_eq!(*pc.locks.lock().unwrap(), ["pat"]);

            server.say(r#"{"op":1,"d":null}"#); // Discord asks for a heartbeat
            assert_eq!(from_bot(&server, 1)["d"], 2);
            stop.set();
            listening.join().unwrap();
        });
    }

    #[test]
    fn a_token_discord_turns_down_ends_it_and_a_dropped_connection_does_not() {
        let (server, discord) = pretend();
        let home = Scratch::new();
        let stop = Event::named(&home.name("stop"), true).unwrap();
        let commands: Arc<dyn Commands> = Arc::new(Pc::default());
        std::thread::scope(|scope| {
            let listening = scope.spawn(|| listen(&home, &discord, TOKEN, &commands, &stop));
            hello(&server);
            server.hang_up(1001); // gone: it comes back
            hello(&server);
            server.hang_up(4004); // wrong token: it stops
            listening.join().unwrap();
            listen(&home, &discord, &TOKEN.replace("fake", "fale"), &commands, &stop);
        });
        assert_eq!(home.log_text().matches("Not listening for /lock any more.").count(), 2);
    }

    #[test]
    fn a_team_makes_a_bot_too() {
        let team = json!({ "owner": { "id": "1" }, "team": { "members": [{ "user": { "id": "2" } }, { "user": { "id": "3" } }] } });
        assert_eq!(makers(&team).unwrap(), HashSet::from(["2".to_owned(), "3".to_owned()]));
        assert_eq!(makers(&json!({ "owner": { "id": "1" }, "team": null })).unwrap(), HashSet::from(["1".to_owned()]));
        assert!(makers(&json!({})).is_err());
    }
}
