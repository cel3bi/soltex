use super::super::identity::Process;
use super::super::models::AudioBus;
use super::super::server::{read_token, serve};
use super::*;
use crate::devices::fake::World;
use std::sync::Arc;
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::System::Threading::WaitForSingleObject;

/// Not a test of its own: the process the others start. Its devices are pretend ones.
#[test]
#[ignore = "the other tests start this in a process of its own"]
fn engine_process() {
    let args: Vec<String> = std::env::args().skip_while(|arg| arg != "--").skip(1).collect();
    let Some((mode, args)) = args.split_first() else { return };
    let invitation = Invitation::parse(args).unwrap();
    let crashed = invitation.profile.with_file_name("crashed");
    if mode == "hang" {
        std::thread::sleep(Duration::from_secs(20));
    } else if mode == "crash" && !crashed.exists() {
        std::fs::write(crashed, []).unwrap();
        let pipe = Pipe::serve(&invitation.pipe).unwrap();
        pipe.accept(Limits::within(Duration::from_secs(20))).unwrap();
        pipe.read(&mut [0; 4], Limits::within(Duration::from_secs(20))).unwrap();
        std::process::exit(9);
    }
    let token = read_token(std::io::stdin(), Duration::from_secs(20)).unwrap();
    let world = World::new();
    match serve(&invitation, &token, Arc::new(move || Ok(world.devices()))) {
        Ok(()) => std::process::exit(0),
        Err(error) if error.kind() == ErrorKind::Busy => std::process::exit(EXIT_IN_USE),
        Err(_) => std::process::exit(1),
    }
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        Self(std::env::temp_dir().join(format!("soltex-engine-client-{name}-{}", std::process::id())))
    }

    fn client(&self, mode: &str) -> HostClient {
        let test = "host::client::tests::engine_process";
        let arguments = [test, "--exact", "--ignored", "--nocapture", "--", mode].map(str::to_owned).to_vec();
        HostClient::new(HostProgram { path: std::env::current_exe().unwrap(), arguments }, self.0.clone())
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn process_of(client: &HostClient) -> Process {
    Process::open(client.running.as_ref().unwrap().child.id()).unwrap()
}

fn has_ended(process: &Process) -> bool {
    unsafe { WaitForSingleObject(process.handle(), 5000) == WAIT_OBJECT_0 }
}

#[test]
fn runs_the_engine_in_its_own_process() {
    let folder = Folder::new("runs");
    let mut client = folder.client("serve");
    assert!(client.close().is_ok(), "nothing to end yet");
    let first = client.request(Action::Read).unwrap();
    assert!(!first.running && !first.start_requested && first.endpoints.len() == 5);
    let process = process_of(&client);
    let mut profile = AudioProfile::default();
    let channel = &mut profile.channels[AudioBus::Game];
    channel.enabled = true;
    channel.capture_endpoint_id = Some("capture-game".into());
    channel.render_endpoint_id = Some("speaker-a".into());
    client.request(Action::Apply(Box::new(profile.clone()))).unwrap();
    assert!(client.request(Action::Start).unwrap().running);
    assert!(client.request(Action::StartTest("capture-mic".into())).unwrap().microphone_test.unwrap().running);
    client.request(Action::StopTest).unwrap();
    let refused = client.request(Action::StartStream).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Busy);
    // The refusal didn't cost the connection, and a lost connection doesn't cost the sound.
    assert!(client.running.as_ref().unwrap().pipe.is_some());
    client.running.as_mut().unwrap().pipe = None;
    assert!(client.request(Action::Read).unwrap().running);

    let mut second = folder.client("serve");
    assert_eq!(second.request(Action::Read).unwrap_err().message(), "Another audio host already owns this user/profile.");
    assert!(client.request(Action::Read).unwrap().running);

    client.close().unwrap();
    client.close().unwrap();
    assert!(has_ended(&process));
    // The next one starts stopped, with the saved settings.
    let again = client.request(Action::Read).unwrap();
    assert!(!again.running && again.profile == profile);
}

#[test]
fn an_engine_that_crashes_is_started_again_for_the_next_request_only() {
    let folder = Folder::new("crash");
    let mut client = folder.client("crash");
    let lost = client.request(Action::Start).unwrap_err();
    assert_eq!(lost.kind(), ErrorKind::Connection);
    assert!(lost.message().starts_with("Lost the connection to the audio engine."), "{lost}");
    assert!(has_ended(&process_of(&client)));
    let state = client.request(Action::Read).unwrap();
    assert!(!state.start_requested, "the start that got no answer must not be repeated");
    client.close().unwrap();
}

#[test]
fn an_engine_that_hangs_is_ended_by_force() {
    let folder = Folder::new("hang");
    let mut client = folder.client("hang");
    (client.request_patience, client.close_patience) = (Duration::from_millis(400), Duration::from_millis(100));
    let error = client.request(Action::Read).unwrap_err();
    assert_eq!((error.kind(), error.message()), (ErrorKind::Timeout, "The audio engine didn't answer in time."));
    let process = process_of(&client);
    assert!(client.close().unwrap_err().message().contains("required a forced stop"));
    assert!(has_ended(&process));
}

#[test]
fn a_missing_program_is_explained() {
    let folder = Folder::new("missing");
    let program = HostProgram { path: folder.0.join("missing.exe"), arguments: Vec::new() };
    let error = HostClient::new(program, folder.0.clone()).request(Action::Read).unwrap_err();
    assert_eq!(error.message(), "The audio engine is missing from this installation. Reinstall Soltex to restore it.");
}
