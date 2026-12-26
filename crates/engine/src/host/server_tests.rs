use super::*;
use crate::devices::fake::World;
use crate::host::models::{AudioBus, AudioProfile};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::JoinHandle;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

const TOKEN: &str = "00112233445566778899AABBCCDDEEFF00112233445566778899aabbccddeeff";
const PATIENCE: Duration = Duration::from_secs(20);

fn invitation() -> Invitation {
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    let id = format!("{}-{}", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed));
    Invitation {
        pipe: format!("Soltex.Audio.Host.Test-{id}"),
        profile: std::env::temp_dir().join(format!("soltex-engine-server-{id}.json")),
        owner: std::process::id(),
        owner_start: identity::own_start().unwrap(),
    }
}

/// An engine in this process, with pretend devices.
struct Server {
    invitation: Invitation,
    world: World,
    thread: JoinHandle<Result<()>>,
}

impl Server {
    fn start() -> Self {
        Self::of(invitation())
    }

    fn of(invitation: Invitation) -> Self {
        let world = World::new();
        let (at, devices) = (invitation.clone(), world.clone());
        let thread = std::thread::spawn(move || serve(&at, TOKEN, Arc::new(move || Ok(devices.devices()))));
        Self { invitation, world, thread }
    }

    fn connect(&self) -> Pipe {
        Pipe::connect(&self.invitation.pipe, std::process::id(), Limits::within(PATIENCE), || !self.thread.is_finished()).unwrap()
    }

    fn shut_down(self) -> World {
        assert_eq!(ask(&self.connect(), request(operation::SHUTDOWN)).error, None);
        self.thread.join().unwrap().unwrap();
        let _ = std::fs::remove_file(&self.invitation.profile);
        assert!(!self.world.anything_open());
        self.world
    }
}

fn request(operation: &str) -> Request {
    Request { version: VERSION, id: "request".into(), token: TOKEN.into(), operation: operation.into(), ..Request::default() }
}

fn ask(pipe: &Pipe, request: Request) -> Reply {
    protocol::write(pipe, &request, Limits::within(PATIENCE)).unwrap();
    let reply: Reply = protocol::read(pipe, Limits::within(PATIENCE), PATIENCE).unwrap();
    assert!(reply.version == VERSION && reply.id == request.id);
    reply
}

fn game() -> AudioProfile {
    let mut profile = AudioProfile::default();
    let channel = &mut profile.channels[AudioBus::Game];
    channel.enabled = true;
    channel.capture_endpoint_id = Some("capture-game".into());
    channel.render_endpoint_id = Some("speaker-a".into());
    profile
}

#[test]
fn every_operation_works_through_the_pipe() {
    let server = Server::start();
    let pipe = server.connect();
    let state = |request: Request| {
        let reply = ask(&pipe, request);
        assert_eq!(reply.error, None);
        reply.snapshot.unwrap()
    };
    let first = state(request(operation::READ));
    assert!(!first.running && !first.start_requested && first.endpoints.len() == 5 && server.world.state().events.is_empty());
    let applied = state(Request { profile: Some(game()), ..request(operation::APPLY) });
    assert!(applied.profile == game() && !applied.running && server.invitation.profile.exists());
    let started = state(request(operation::START));
    assert!(started.running && started.start_requested);
    assert_eq!(started.channel(AudioBus::Game).unwrap().active_render_id.as_deref(), Some("speaker-a"));
    let tested = state(Request { capture_endpoint_id: Some("capture-mic".into()), ..request(operation::START_TEST) });
    assert!(tested.microphone_test.unwrap().running);
    assert!(!state(request(operation::STOP_TEST)).microphone_test.unwrap().running);
    assert!(!state(request(operation::STOP)).running);
    let stream = ask(&pipe, request(operation::START_STREAM));
    assert!(stream.snapshot.is_none() && stream.error.unwrap().starts_with("Choose two available"));
    for incomplete in ["", "dance", operation::APPLY, operation::START_TEST] {
        let reply = ask(&pipe, request(incomplete));
        assert_eq!(reply.error.as_deref(), Some("Unknown or incomplete audio host operation."));
        assert_eq!(reply.error_kind, Some(ErrorKind::Invalid));
    }
    drop(pipe);
    assert!(server.shut_down().state().closed);
}

#[test]
fn only_one_engine_works_for_a_user_and_folder() {
    let server = Server::start();
    ask(&server.connect(), request(operation::READ));
    let made = Arc::new(AtomicU32::new(0));
    let count = made.clone();
    let second = serve(
        &server.invitation,
        TOKEN,
        Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
            Err(Error::device("Never."))
        }),
    );
    assert_eq!(second.unwrap_err().message(), "Another audio host already owns this user/profile.");
    assert_eq!(made.load(Ordering::Relaxed), 0);
    ask(&server.connect(), request(operation::READ));
    server.shut_down();
}

#[test]
fn clients_that_hang_up_at_once_change_nothing() {
    let server = Server::start();
    ask(&server.connect(), Request { profile: Some(game()), ..request(operation::APPLY) });
    ask(&server.connect(), request(operation::START));
    for _ in 0..40 {
        drop(server.connect());
    }
    let reply = ask(&server.connect(), request(operation::READ));
    assert!(reply.snapshot.unwrap().running && server.world.running("speaker-a"));
    server.shut_down();
}

#[test]
fn strangers_and_nonsense_are_cut_off() {
    let server = Server::start();
    let start = request(operation::START);
    let wrong = [
        Request { version: 2, ..start.clone() },
        Request { token: TOKEN.to_ascii_uppercase(), ..start.clone() },
        Request { token: String::new(), ..start.clone() },
        Request { id: String::new(), ..start.clone() },
    ];
    let cut_off = |pipe: &Pipe| assert_eq!(pipe.read(&mut [0], Limits::within(PATIENCE)), Err(End::Closed));
    for request in wrong {
        let pipe = server.connect();
        protocol::write(&pipe, &request, Limits::within(PATIENCE)).unwrap();
        cut_off(&pipe);
    }
    let too_long = (protocol::MAXIMUM_MESSAGE as u32 + 1).to_le_bytes();
    for bytes in [&too_long[..], &[0, 0, 0, 0], &[2, 0, 0, 0, b'{', b'['], &[255; 4]] {
        let pipe = server.connect();
        pipe.write(bytes, Limits::within(PATIENCE)).unwrap();
        cut_off(&pipe);
    }
    assert!(server.world.state().lists == 0, "nobody without the secret gets as far as the devices");
    server.shut_down();
}

#[test]
fn nobody_can_hold_a_transfer_open() {
    let server = Server::start();
    let pipe = server.connect();
    // The server never answers a silent client, so only the limit ends this.
    assert_eq!(pipe.read(&mut [0], Limits::within(Duration::from_millis(30))), Err(End::TimedOut));
    let stopped = crate::event::Event::lasting().unwrap();
    stopped.set();
    assert_eq!(pipe.read(&mut [0], Limits { stop: Some(stopped.handle()), until: None }), Err(End::Stopped));
    // An abandoned transfer leaves the connection usable.
    ask(&pipe, request(operation::READ));
    drop(pipe);
    server.shut_down();
}

#[test]
fn the_engine_ends_with_its_app() {
    let stale = Invitation { owner_start: identity::own_start().unwrap() + 1, ..invitation() };
    let made = Arc::new(AtomicU32::new(0));
    let count = made.clone();
    let nobody = serve(
        &stale,
        TOKEN,
        Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
            Err(Error::device("Never."))
        }),
    );
    assert!(nobody.is_ok() && made.load(Ordering::Relaxed) == 0, "another process with the owner's number is not the owner");

    // A process that ends when its input does.
    let mut app = Command::new("cmd.exe");
    app.args(["/d", "/c", "set /p wait="]).stdin(Stdio::piped()).stdout(Stdio::null()).creation_flags(CREATE_NO_WINDOW.0);
    let mut app = app.spawn().unwrap();
    let owner_start = Process::open(app.id()).unwrap().started().unwrap();
    let server = Server::of(Invitation { owner: app.id(), owner_start, ..invitation() });
    let pipe = server.connect();
    ask(&pipe, Request { profile: Some(game()), ..request(operation::APPLY) });
    assert!(ask(&pipe, request(operation::START)).snapshot.unwrap().running);
    drop(app.stdin.take());
    server.thread.join().unwrap().unwrap();
    assert!(!server.world.anything_open() && server.world.state().closed);
    app.wait().unwrap();
    let _ = std::fs::remove_file(&server.invitation.profile);
}

#[test]
fn windows_audio_may_come_back_later() {
    let world = World::new();
    let (at, devices, tries) = (invitation(), world.clone(), AtomicU32::new(0));
    let open = move || match tries.fetch_add(1, Ordering::Relaxed) {
        0 => Err(Error::device("Windows audio is unavailable.")),
        _ => Ok(devices.devices()),
    };
    let to = at.clone();
    let server = Server { world, thread: std::thread::spawn(move || serve(&to, TOKEN, Arc::new(open))), invitation: at };
    let pipe = server.connect();
    let reply = ask(&pipe, request(operation::READ));
    assert_eq!((reply.error.as_deref(), reply.error_kind), (Some("Windows audio is unavailable."), Some(ErrorKind::Device)));
    assert!(ask(&pipe, request(operation::READ)).snapshot.is_some());
    drop(pipe);
    server.shut_down();
}

#[test]
fn a_shutdown_that_leaves_a_device_open_is_reported() {
    let server = Server::start();
    let pipe = server.connect();
    ask(&pipe, Request { profile: Some(game()), ..request(operation::APPLY) });
    ask(&pipe, request(operation::START));
    server.world.state().refuse_to_close.insert("speaker-a".into());
    let reply = ask(&pipe, request(operation::SHUTDOWN));
    assert!(reply.error.unwrap().contains("did not confirm clean shutdown"));
    assert!(server.thread.join().unwrap().is_err());
    let _ = std::fs::remove_file(&server.invitation.profile);
}

#[test]
fn only_a_complete_invitation_is_accepted() {
    let invitation = invitation();
    let args = invitation.to_args();
    assert_eq!(Invitation::parse(&args).unwrap(), invitation);
    assert!(!args.iter().any(|arg| arg.contains(TOKEN)));
    let refused = |change: &dyn Fn(&mut Vec<String>)| {
        let mut args = args.clone();
        change(&mut args);
        assert!(Invitation::parse(&args).unwrap_err().message().contains("must be launched by its Soltex client"), "{args:?}");
    };
    refused(&|args| args.clear());
    refused(&|args| _ = args.pop());
    refused(&|args| args.push("--more".into()));
    refused(&|args| args.swap(0, 2));
    refused(&|args| args[1] = "Other.Pipe".into());
    refused(&|args| args[1] = r"Soltex.Audio.Host.\..\other".into());
    refused(&|args| args[1] = format!("Soltex.Audio.Host.{}", "x".repeat(80)));
    refused(&|args| args[3] = TOKEN.into());
    refused(&|args| args[7] = "-5".into());
    refused(&|args| args[9] = "+5".into());
    assert_eq!(run_audio_host(&[]), EXIT_FAILED);
}

#[test]
fn the_secret_has_to_arrive_whole_and_in_time() {
    let read = |text: &str| read_token(std::io::Cursor::new(text.as_bytes().to_vec()), PATIENCE);
    assert_eq!(read(&format!("{TOKEN}\n")).unwrap(), TOKEN);
    assert_eq!(read(&format!("{TOKEN}\r\nmore")).unwrap(), TOKEN);
    for text in ["", "\n", &TOKEN[1..], &format!("{TOKEN}0\n"), &format!("{TOKEN}{TOKEN}\n"), &TOKEN.replace('0', "x")] {
        assert!(read(text).unwrap_err().message().contains("did not receive a valid session secret"), "{text}");
    }
    let (silent, _writer) = std::io::pipe().unwrap();
    assert!(read_token(silent, Duration::from_millis(30)).is_err());
}
