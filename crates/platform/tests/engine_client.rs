use std::path::Path;
use std::thread;
use std::time::Duration;

use disktop_core::{CancelToken, Error, Result};
use disktop_platform::engine_client::{ClientLimits, NativeHelperClient};
use serde_json::json;

const HELLO: &str = r#"{"helperVersion":"0","supportedOperations":[]}"#;

fn say(version: u8, id: &str, event: &str) -> String {
    format!(r#"{{"protocolVersion":{version},"requestId":"{id}","eventId":"1",{event}}}"#)
}

fn launch(script: &str) -> Result<NativeHelperClient> {
    let limits = ClientLimits {
        shutdown_grace: Duration::from_millis(200),
        ..ClientLimits::default()
    };
    NativeHelperClient::launch(Path::new("/bin/sh"), &["-c", script], limits)
}

fn after_hello(script: &str) -> NativeHelperClient {
    let hello = say(
        1,
        "hello-1",
        &format!(r#""event":"complete","result":{HELLO}"#),
    );
    launch(&format!("read -r hello; echo '{hello}'; {script}")).unwrap()
}

#[test]
fn a_handshake_that_does_not_match_is_refused() {
    let complete = |result: &str| format!(r#""event":"complete","result":{result}"#);
    let refused = r#""event":"error","error":{"code":"x","message":"too old"}"#.to_owned();
    for (version, id, event, reason) in [
        (2, "hello-1", complete(HELLO), "invalid protocol event"),
        (1, "different", complete(HELLO), "exited with status 0"),
        (1, "hello-1", complete("{}"), "Invalid native handshake"),
        (
            1,
            "hello-1",
            complete(r#"{"helperVersion":2,"supportedOperations":[]}"#),
            "Invalid native handshake",
        ),
        (1, "hello-1", refused, "too old"),
    ] {
        let answer = say(version, id, &event);
        match launch(&format!("read -r hello; echo '{answer}'")) {
            Err(Error::CapabilityUnavailable(capability)) => assert!(
                capability.explanation.contains(reason),
                "{answer}: {}",
                capability.explanation
            ),
            _ => panic!("{answer} was accepted"),
        }
    }
}

#[test]
fn an_answer_in_another_protocol_version_fails_its_request() {
    let answer = say(99, "probe-2", r#""event":"complete","result":{}"#);
    let mut client = after_hello(&format!("read -r line; echo '{answer}'; cat >/dev/null"));
    let error = client.request("probe", json!({}), &CancelToken::new());
    let error = error.unwrap_err().to_string();
    assert!(error.contains("invalid protocol event"), "{error}");
}

#[test]
fn a_line_longer_than_any_one_read_arrives_whole() {
    let answer = say(
        1,
        "probe-2",
        r#""event":"complete","result":{"padding":"@"}"#,
    );
    let (before, after) = answer.split_once('@').unwrap();
    let mut client = after_hello(&format!(
        "read -r line; printf %s '{before}'; head -c 4194304 /dev/zero | tr '\\0' p; echo '{after}'; cat >/dev/null"
    ));
    let event = client.request("probe", json!({}), &CancelToken::new());
    let event = event.unwrap();
    let padding = event.field("result")["padding"].as_str().unwrap();
    assert!(padding.len() == 4 << 20 && padding.bytes().all(|byte| byte == b'p'));
}

#[test]
fn a_slow_reader_gets_the_last_progress_and_every_item_outcome_in_order() {
    let progress = say(1, "trash-2", r#""event":"progress","progress":{"at":&}"#);
    let item = say(
        1,
        "trash-2",
        r#""event":"item-result","itemResult":{"at":&}"#,
    );
    let complete = say(1, "trash-2", r#""event":"complete","result":{}"#);
    let mut client = after_hello(&format!(
        "read -r line; seq 0 4999 | sed 's/.*/{progress}/'; seq 0 1999 | sed 's/.*/{item}/'; echo '{complete}'; cat >/dev/null"
    ));
    let (mut latest, mut items) = (None, Vec::new());
    let outcome = client.stream(
        "trash",
        json!({}),
        &mut |event| {
            if latest.is_none() {
                thread::sleep(Duration::from_millis(100));
            }
            match event.kind() {
                "progress" => latest = event.field("progress")["at"].as_u64(),
                _ => items.extend(event.field("itemResult")["at"].as_u64()),
            }
            Ok(())
        },
        &CancelToken::new(),
    );
    assert_eq!(outcome.unwrap().kind(), "complete");
    assert_eq!(latest, Some(4999));
    assert!(items.iter().copied().eq(0..2000), "{} items", items.len());
}
