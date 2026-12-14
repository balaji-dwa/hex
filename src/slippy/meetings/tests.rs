use std::os::unix::fs::PermissionsExt;

use serde_json::{Value, json};

use super::*;
use crate::meeting::{MeetingCalendar, TitleSource, TrackManifest};
use crate::slippy::tests::{MEMBER, Mock, TempDir};

const ORIGIN: &str = "https://team.example/";
const ID: &str = "1700000000000-1";
const UUID: &str = "f79c1f2c-f454-4da9-a8c3-62f3da8efbd7";
const TRANSCRIPT: &str = concat!(
    "{\"source\":\"system\",\"start_ms\":5,\"end_ms\":100,\"text\":\" Hello. \",\"speaker\":\"s1\"}\n",
    "{\"source\":\"microphone\",\"start_ms\":110,\"end_ms\":555,\"text\":\"Ready.\"}\n",
);
const NOW: u64 = 9_000_000_000_000;

fn manifest() -> MeetingManifest {
    serde_json::from_value(json!({
        "schema_version": 1,
        "id": ID,
        "title": "Weekly planning",
        "title_source": "calendar",
        "status": "complete",
        "created_at_ms": 1700000000000_u64,
        "ended_at_ms": 1700000060000_u64,
        "duration_ms": 60000,
        "app": "Zoom",
        "system": TrackManifest::default(),
        "microphone": TrackManifest::default(),
        "calendar": {
            "title": "Weekly planning",
            "attendees": ["Private Attendee"],
            "external_id": "calendar-uid",
            "scheduled_start_ms": 1700000000000_u64,
            "scheduled_end_ms": 1700001800000_u64,
            "room_key": "zoom:123456789"
        },
        "provisional_title": "A local title",
        "export_path": "/local/notes.md",
    }))
    .unwrap()
}

struct Fixture {
    temp: TempDir,
    meetings: PathBuf,
    directory: PathBuf,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new();
        let root = temp.0.join("meeting-sync");
        let meetings = temp.0.join("meetings");
        let directory = meetings.join(ID);
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("transcript.ndjson"), TRANSCRIPT).unwrap();
        let fixture = Self {
            temp,
            meetings,
            directory,
            root,
        };
        fixture.save_manifest(&manifest());
        fixture
    }

    fn save_manifest(&self, manifest: &MeetingManifest) {
        fs::write(
            self.directory.join("manifest.json"),
            serde_json::to_vec(manifest).unwrap(),
        )
        .unwrap();
    }

    fn enroll(&self, origin: &str, member: &str) -> PathBuf {
        let mut started = manifest();
        started.status = MeetingStatus::Recording;
        Outbox::enroll(&self.root, &started, Some((origin, member))).unwrap();
        Outbox::for_account(&self.root, origin, member)
            .records()
            .next()
            .unwrap()
    }

    fn run(
        &self,
        path: &Path,
        now: u64,
        send: impl FnOnce(&[u8]) -> Result<u16, AuthError>,
    ) -> Result<(), AuthError> {
        process(
            path,
            &mut Record::load(path).unwrap(),
            &self.directory,
            now,
            send,
        )
    }
}

#[test]
fn wire_body_matches_the_v1_contract_exactly() {
    let fixture = Fixture::new();
    let bytes = payload(&fixture.directory, &manifest(), UUID).unwrap();
    let expected = concat!(
        "{\"v\":1,\"recordingId\":\"f79c1f2c-f454-4da9-a8c3-62f3da8efbd7\",",
        "\"startedAtMs\":1700000000000,\"endedAtMs\":1700000060000,\"durationMs\":60000,",
        "\"title\":\"Weekly planning\",\"app\":\"Zoom\",\"calendar\":{",
        "\"uidHash\":\"50fde828710eebc4942a7e649aebbeef547c9766945b08ba2e70409a293c7928\",",
        "\"callHash\":\"6483cd756aec5753e9eb7ff737c51600e218930440a7efae2c4159ecc9e2c48e\",",
        "\"occurrenceStartMs\":1700000000000,\"occurrenceEndMs\":1700001800000},",
        "\"entries\":[{\"source\":\"system\",\"startMs\":5,\"endMs\":100,\"text\":\"Hello.\"},",
        "{\"source\":\"microphone\",\"startMs\":110,\"endMs\":555,\"text\":\"Ready.\"}]}",
    );
    assert_eq!(bytes, expected.as_bytes());
}

#[test]
fn omits_default_title_and_unrecognized_calendar_url() {
    let fixture = Fixture::new();
    let mut manifest = manifest();
    manifest.title_source = Some(TitleSource::Default);
    manifest.app = None;
    let event = crate::calendar::CalendarEvent {
        url: Some("https://example.test/123?pwd=private".into()),
        ..Default::default()
    };
    let meeting = crate::calendar::CalendarMeeting::from_event(&event);
    manifest.calendar = Some(MeetingCalendar {
        room_key: meeting.room_key,
        ..Default::default()
    });
    let bytes = payload(&fixture.directory, &manifest, UUID).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    for key in ["title", "app", "calendar"] {
        assert!(!value.as_object().unwrap().contains_key(key));
    }
}

#[test]
fn only_a_live_recording_with_a_stored_session_enrolls() {
    let fixture = Fixture::new();
    let session = fixture.temp.0.join("session.json");
    let auth = Client::new(session.clone(), ORIGIN, None).unwrap();
    let mut started = manifest();
    started.status = MeetingStatus::Recording;
    let member = auth.stored_member_sub();
    assert!(member.is_none());
    Outbox::enroll(&fixture.root, &started, None).unwrap();

    let auth = crate::team_auth::test_client(session, ORIGIN, MEMBER, "example-access");
    let member = auth.stored_member_sub().unwrap();
    let identity = Some((auth.origin(), member.as_str()));
    started.imported = true;
    Outbox::enroll(&fixture.root, &started, identity).unwrap();
    Outbox::enroll(&fixture.root, &manifest(), identity).unwrap();
    assert!(!fixture.root.exists());

    let path = fixture.enroll(auth.origin(), &member);
    let record = Record::load(&path).unwrap();
    let id = &record.marker.recording_id;
    assert_eq!(id.len(), 36);
    assert_eq!(id.as_bytes()[14], b'4');
    assert!(b"89ab".contains(&id.as_bytes()[19]));
    assert!(
        id.bytes()
            .all(|byte| byte == b'-' || byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );
    assert_eq!(record.marker.local_id, ID);
    assert_eq!(record.state, OutboxState::AwaitingFinal);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(fixture.enroll(auth.origin(), &member), path);
    assert_eq!(Record::load(&path).unwrap().marker.recording_id, *id);
    assert_eq!(
        Outbox::for_account(&fixture.root, ORIGIN, "another")
            .records()
            .count(),
        0
    );
}

#[test]
fn restart_reconciles_awaiting_final_then_exactly_replays_a_lost_response() {
    let fixture = Fixture::new();
    let path = fixture.enroll(ORIGIN, MEMBER);
    let mut recording = manifest();
    recording.status = MeetingStatus::Recording;
    fixture.save_manifest(&recording);
    fixture
        .run(&path, NOW, |_| panic!("recording has no final transcript"))
        .unwrap();
    assert_eq!(
        Record::load(&path).unwrap().state,
        OutboxState::AwaitingFinal
    );

    fixture.save_manifest(&manifest());
    let mut first_body = Vec::new();
    fixture
        .run(&path, NOW, |body| {
            first_body.extend_from_slice(body);
            assert_eq!(Record::load(&path).unwrap().state, OutboxState::ready(body));
            Err(AuthError::Service)
        })
        .unwrap();
    assert_eq!(
        Record::load(&path).unwrap().state,
        OutboxState::Ready {
            frozen_digest: sha256(&first_body),
            attempts: 1,
            next_attempt_ms: NOW + 15_000,
        },
    );

    fixture
        .run(&path, NOW + 15_000, |body| {
            assert_eq!(body, first_body);
            Ok(200)
        })
        .unwrap();
    assert_eq!(Record::load(&path).unwrap().state, OutboxState::Sent);
    fixture
        .run(&path, NOW + 30_000, |_| {
            panic!("accepted recording already sent")
        })
        .unwrap();
}

#[test]
fn rate_limit_and_server_errors_back_off_before_retrying() {
    let fixture = Fixture::new();
    let path = fixture.enroll(ORIGIN, MEMBER);
    let mut time = NOW;
    for (index, status) in [429, 503, 500, 502, 429, 503, 429, 503]
        .into_iter()
        .enumerate()
    {
        fixture.run(&path, time, |_| Ok(status)).unwrap();
        let OutboxState::Ready {
            next_attempt_ms,
            attempts,
            ..
        } = Record::load(&path).unwrap().state
        else {
            panic!("the outbox must remain ready");
        };
        assert_eq!(attempts, index as u32 + 1);
        assert_eq!(next_attempt_ms - time, (15_000 << index).min(900_000));
        fixture
            .run(&path, next_attempt_ms - 1, |_| {
                panic!("attempt was too early")
            })
            .unwrap();
        time = next_attempt_ms;
    }
    fixture.run(&path, time, |_| Ok(202)).unwrap();
    assert_eq!(Record::load(&path).unwrap().state, OutboxState::Sent);
}

#[test]
fn schema_conflict_and_size_errors_are_permanent() {
    for code in [400, 409, 413] {
        let fixture = Fixture::new();
        let path = fixture.enroll(ORIGIN, MEMBER);
        fixture.run(&path, NOW, |_| Ok(code)).unwrap();
        assert_eq!(
            Record::load(&path).unwrap().state,
            OutboxState::Rejected { code }
        );
        fixture
            .run(&path, NOW + 900_000, |_| panic!("permanent rejection"))
            .unwrap();
    }
}

#[test]
fn terminal_auth_failure_leaves_the_frozen_record_for_reauth() {
    let fixture = Fixture::new();
    let path = fixture.enroll(ORIGIN, MEMBER);
    for (status, error) in [(401, AuthError::Refresh), (403, AuthError::Denied)] {
        assert_eq!(fixture.run(&path, NOW, |_| Ok(status)), Err(error));
        assert!(matches!(
            Record::load(&path).unwrap().state,
            OutboxState::Ready { attempts: 0, .. }
        ));
    }
    fixture.run(&path, NOW, |_| Ok(202)).unwrap();
    assert_eq!(Record::load(&path).unwrap().state, OutboxState::Sent);
}

#[test]
fn a_real_401_refresh_replays_the_identical_meeting_body() {
    let fixture = Fixture::new();
    let server = Mock::start(
        |request| match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/cdn-cgi/access/oauth/token") => (
                200,
                Vec::new(),
                json!({"access_token": "access-1", "refresh_token": "refresh-1", "expires_in": 3600}),
            ),
            ("POST", ENDPOINT) if request.headers["authorization"] == "Bearer access-0" => {
                (401, Vec::new(), json!({}))
            }
            ("POST", ENDPOINT) if request.headers["authorization"] == "Bearer access-1" => {
                (202, Vec::new(), json!({}))
            }
            _ => (404, Vec::new(), json!({})),
        },
    );
    let auth = server.client(&fixture.temp.0);
    let path = fixture.enroll(auth.origin(), MEMBER);
    let outbox = Outbox::for_account(&fixture.root, auth.origin(), MEMBER);
    reconcile_outbox(
        &outbox,
        &fixture.meetings,
        &auth,
        MEMBER,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(Record::load(&path).unwrap().state, OutboxState::Sent);
    let posts: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|request| request.path == ENDPOINT)
        .collect();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].body, posts[1].body);
    assert_eq!(posts[0].headers["content-type"], "application/json");
}

#[test]
fn trash_before_send_drops_a_pending_record() {
    let fixture = Fixture::new();
    let path = fixture.enroll(ORIGIN, MEMBER);
    fixture.run(&path, NOW, |_| Ok(503)).unwrap();
    fs::rename(&fixture.directory, fixture.temp.0.join("trashed")).unwrap();
    fixture
        .run(&path, NOW + 15_000, |_| panic!("meeting was deleted"))
        .unwrap();
    assert!(!path.exists());
}

#[test]
fn an_edit_never_reuses_a_frozen_recording_id_for_different_bytes() {
    let fixture = Fixture::new();
    let path = fixture.enroll(ORIGIN, MEMBER);
    fixture.run(&path, NOW, |_| Ok(429)).unwrap();
    fs::write(
        fixture.directory.join("transcript.ndjson"),
        TRANSCRIPT.lines().last().unwrap(),
    )
    .unwrap();
    fixture
        .run(&path, NOW + 15_000, |_| {
            panic!("changed body must stay local")
        })
        .unwrap();
    assert_eq!(
        Record::load(&path).unwrap().state,
        OutboxState::Rejected { code: 409 }
    );
}

#[test]
fn final_publication_freezes_the_payload_before_the_first_upload() {
    let fixture = Fixture::new();
    let path = fixture.enroll(ORIGIN, MEMBER);
    let mut scanning = Record::load(&path).unwrap();
    let mut original = manifest();
    original.status = MeetingStatus::Transcribing;
    fixture.save_manifest(&original);
    original.status = MeetingStatus::Complete;
    freeze_in(&fixture.root, &fixture.directory, &original);
    let record = Record::load(&path).unwrap();
    let original_body =
        payload(&fixture.directory, &original, &record.marker.recording_id).unwrap();
    assert_eq!(record.state, OutboxState::ready(&original_body));
    fixture
        .run(&path, NOW, |_| {
            panic!("complete manifest has not been published")
        })
        .unwrap();

    original.title = "A local rename".into();
    original.title_source = Some(TitleSource::User);
    fixture.save_manifest(&original);
    process(&path, &mut scanning, &fixture.directory, NOW, |_| {
        panic!("a local rename must not change the team payload")
    })
    .unwrap();
    assert_eq!(
        Record::load(&path).unwrap().state,
        OutboxState::Rejected { code: 409 }
    );
}

#[test]
fn wire_payload_includes_referenced_diarization_speakers_and_entry_ids() {
    use crate::meeting::{NameSource, SpeakerName, VoiceCluster};

    let fixture = Fixture::new();
    let mut m = manifest();
    let s1 = m.speakers.add(
        SpeakerName::parse("Sarah Chen").unwrap(),
        NameSource::CallApp,
    );
    let s2 = m.speakers.add_voice(VoiceCluster::numbered(2).unwrap());
    let _unused = m
        .speakers
        .add(SpeakerName::parse("Never Spoke").unwrap(), NameSource::User);

    let ndjson = format!(
        "{}\n{}\n{}\n",
        json!({"source":"system","start_ms":5,"end_ms":100,"text":"Hi from Sarah.","speaker":s1.to_string()}),
        json!({"source":"system","start_ms":110,"end_ms":200,"text":"Voice two speaking.","speaker":s2.to_string()}),
        json!({"source":"microphone","start_ms":210,"end_ms":300,"text":"My mic.","speaker":s1.to_string()}),
    );
    fs::write(fixture.directory.join("transcript.ndjson"), ndjson).unwrap();

    let bytes = payload(&fixture.directory, &m, UUID).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        value["speakers"],
        json!([
            {"id": "s1", "label": "Sarah Chen", "kind": "named", "from": "app"},
            {"id": "s2", "label": "Speaker 2", "kind": "voice", "from": "voice"}
        ])
    );
    assert_eq!(value["entries"][0]["speaker"], "s1");
    assert_eq!(value["entries"][1]["speaker"], "s2");
    assert!(value["entries"][2].get("speaker").is_none());
}
