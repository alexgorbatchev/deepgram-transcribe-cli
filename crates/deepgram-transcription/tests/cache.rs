use deepgram_transcription::{
    RequestOptions, Response,
    cache::{Cache, request_key, source_key},
};
use serde_json::json;

fn response() -> Response {
    serde_json::from_value(json!({"metadata":{"request_id":"request-one","duration":12.5,"channels":1,"models":["nova-model"]},"results":{"channels":[],"utterances":[{"start":0,"end":1,"speaker":2,"speaker_confidence":0.9,"transcript":"Hello"}]}})).unwrap()
}

#[test]
fn request_keys_match_existing_caches_and_separate_every_field() {
    let base = RequestOptions::default();
    let key = |options: &RequestOptions, preparation| request_key(b"audio", options, preparation);
    // Recorded from the last Go revision.
    assert_eq!(
        key(
            &RequestOptions {
                terms: vec![" Zed ".into(), "Alpha".into()],
                ..base.clone()
            },
            "mono=true;trim=vad;padding=0.3;threshold=0.5;min_speech=0.25;min_silence=1"
        ),
        "9639cd279cb57b260cb91ccc59be814612a57f476dd2572324ea9228108e265b"
    );
    let first = RequestOptions {
        model: "nova-3".into(),
        language: "en".into(),
        ..base.clone()
    };
    let second = RequestOptions {
        model: "nova-3e".into(),
        language: "n".into(),
        ..base.clone()
    };
    let terms = |list: &[&str]| RequestOptions {
        terms: list.iter().map(|term| (*term).to_owned()).collect(),
        ..base.clone()
    };
    assert_ne!(key(&first, ""), key(&second, ""));
    assert_ne!(key(&base, "trim=none"), key(&base, "trim=vad"));
    assert_ne!(key(&base, ""), request_key(b"other audio", &base, ""));
    assert_ne!(
        key(&base, ""),
        key(
            &RequestOptions {
                smart_format: false,
                ..base.clone()
            },
            ""
        )
    );
    assert_ne!(key(&terms(&["ab"]), ""), key(&terms(&["a", "b"]), ""));
    assert_eq!(key(&terms(&["a", "b"]), ""), key(&terms(&["b", " a"]), ""));
}

#[test]
fn envelopes_of_earlier_releases_stay_readable() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::new(dir.path());
    let write = |name: &str, value: serde_json::Value| {
        let key = source_key(name.as_bytes());
        let path = dir.path().join(format!("{key}.json"));
        std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
        key
    };
    let key = write(
        "go",
        json!({
            "record": {"request_id": "go", "filename": "talk.wav", "filepath": "/talk.wav", "source_sha256": "s",
                "sha256": "", "timestamp": "2026-11-20T10:00:00.123456789-08:00", "duration_seconds": 3, "channels": 1,
                "model": "nova-3", "language": "en", "preprocessed": true, "terms": null, "cost_usd": "$0.001"},
            "response": {"metadata": {"request_id": "go", "duration": 3, "channels": 1, "models": null, "created": ""},
                "results": {"channels": null, "utterances": null}},
            "timeline": {"source_duration": 5, "kept": [{"start": 1, "end": 4}]}
        }),
    );
    let envelope = cache.envelope(&key).unwrap();
    assert!(!envelope.untimed());
    let timeline = envelope.timeline.clone().unwrap();
    assert_eq!(timeline.kept.unwrap()[0].end, 4.0);
    let record = envelope.record.unwrap();
    assert_eq!(record.sha256, key);
    assert_eq!(record.language, "en");
    assert_eq!(
        record.timestamp.unwrap().to_rfc3339(),
        "2026-11-20T10:00:00.123456789-08:00"
    );
    cache.save_record(record).unwrap();
    let stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join(format!("{key}.json"))).unwrap())
            .unwrap();
    assert_eq!(
        stored["record"]["timestamp"],
        "2026-11-20T10:00:00.123456789-08:00"
    );
    assert_eq!(stored["timeline"]["source_duration"], 5.0);
    assert!(stored["record"].get("terms").is_none());
    assert!(stored["record"].get("cost_is_actual").is_none());

    let untimed = write(
        "untimed",
        json!({"record": {"timestamp": "0001-01-01T00:00:00Z", "preprocessed": true, "source_sha256": "u"},
            "response": {"results": {}}}),
    );
    let envelope = cache.envelope(&untimed).unwrap();
    assert!(envelope.untimed());
    assert_eq!(envelope.record.as_ref().unwrap().timestamp, None);
    cache.save(&untimed, &envelope).unwrap();
    let text = std::fs::read_to_string(dir.path().join(format!("{untimed}.json"))).unwrap();
    assert!(text.contains("0001-01-01T00:00:00Z") && !text.contains("timeline"));
    assert!(cache.find_source("u").unwrap().response.is_some());

    let empty = write("empty", json!({"record": null, "response": null}));
    assert!(cache.response(&empty).is_err());
    let partial = write("partial", json!({"metadata": {"request_id": "raw"}}));
    assert_eq!(cache.response(&partial).unwrap().metadata.request_id, "raw");
}

#[cfg(unix)]
#[test]
fn rewritten_entries_keep_their_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::new(dir.path());
    let key = source_key(b"shared");
    cache.save_response(&key, &response()).unwrap();
    let path = dir.path().join(format!("{key}.json"));
    let mode = || std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(), 0o600);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    cache.save_response(&key, &response()).unwrap();
    assert_eq!(mode(), 0o644);
}

#[test]
fn raw_responses_remain_readable_but_are_not_invented_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::new(dir.path());
    let key = source_key(b"legacy");
    std::fs::write(
        dir.path().join(format!("{key}.json")),
        serde_json::to_vec(&response()).unwrap(),
    )
    .unwrap();
    assert_eq!(
        cache.response(&key).unwrap().metadata.request_id,
        "request-one"
    );
    assert!(cache.records().unwrap().is_empty());
    assert_eq!(cache.response_count().unwrap(), 1);
    assert!(cache.envelope("../escape").is_err());
}

#[test]
fn saving_responses_preserves_billed_history_and_history_only_is_not_a_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::new(dir.path());
    let key = source_key(b"job");
    let record = serde_json::from_value(json!({"request_id":"request-one","sha256":key,"source_sha256":source_key(b"source"),"filename":"talk.wav","timestamp":"2026-10-14T12:00:00Z","cost_usd":"$0.123","cost_is_actual":true})).unwrap();
    cache.save_record(record).unwrap();
    assert!(cache.response(&key).is_err());
    assert_eq!(cache.response_count().unwrap(), 0);
    cache.save_response(&key, &response()).unwrap();
    assert_eq!(cache.response_count().unwrap(), 1);
    cache.save_response(&key, &response()).unwrap();
    let stored = cache.envelope(&key).unwrap();
    cache.save_record(stored.record.clone().unwrap()).unwrap();
    assert_eq!(cache.response(&key).unwrap(), response());
    assert_eq!(stored.record.as_ref().unwrap().cost_usd, "$0.123");
    assert!(stored.record.as_ref().unwrap().cost_is_actual);
    assert_eq!(
        cache.find_source(&source_key(b"source")).unwrap().record,
        stored.record
    );
    assert_eq!(cache.find_request(" REQUEST-ONE ").unwrap().sha256, key);
    std::fs::write(dir.path().join("unrelated.json"), "{}").unwrap();
    std::fs::create_dir(
        dir.path()
            .join(format!("{}.json", source_key(b"directory"))),
    )
    .unwrap();
    assert_eq!(cache.clear().unwrap(), 1);
    assert!(dir.path().join("unrelated.json").exists());
    assert!(cache.records().unwrap().is_empty());
}

#[test]
fn content_lookup_selects_newest_record_and_never_matches_a_reused_filename() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::new(dir.path().join("cache"));
    let source = dir.path().join("talk.wav");
    std::fs::write(&source, b"recording one").unwrap();
    for day in [12, 14] {
        let key = source_key(format!("options {day}").as_bytes());
        let record = serde_json::from_value(json!({"request_id":format!("request-{day}"),"sha256":key,"source_sha256":source_key(b"recording one"),"filename":"talk.wav","timestamp":format!("2026-10-{day}T12:00:00Z")})).unwrap();
        cache.save_record(record).unwrap();
        cache.save_response(&key, &response()).unwrap();
    }
    assert_eq!(
        cache
            .find_target(source.to_str().unwrap())
            .unwrap()
            .request_id,
        "request-14"
    );
    assert_eq!(
        cache
            .find_source(&source_key(b"recording one"))
            .unwrap()
            .record
            .unwrap()
            .request_id,
        "request-14"
    );
    std::fs::write(&source, b"different recording").unwrap();
    assert!(cache.find_target(source.to_str().unwrap()).is_err());
    assert_eq!(
        cache.find_target("REQUEST-12").unwrap().request_id,
        "request-12"
    );
    assert!(cache.find_request("unknown").is_err());
    assert!(cache.find_source("unknown").is_err());
    let corrupt = source_key(b"corrupt");
    std::fs::write(cache.directory().join(format!("{corrupt}.json")), "{").unwrap();
    assert!(cache.save_response(&corrupt, &response()).is_err());
    assert_eq!(cache.records().unwrap().len(), 2);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(cache.directory())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(
                cache
                    .directory()
                    .join(format!("{}.json", source_key(b"options 14")))
            )
            .unwrap()
            .permissions()
            .mode()
                & 0o777,
            0o600
        );
    }
}

#[test]
fn cache_missing_locations_and_destructive_root_aliases_are_handled() {
    let dir = tempfile::tempdir().unwrap();
    let missing = Cache::new(dir.path().join("missing"));
    assert!(missing.records().unwrap().is_empty());
    assert_eq!(missing.clear().unwrap(), 0);
    assert!(Cache::new("").clear().is_err());
    assert!(Cache::new("/").clear().is_err());
    if let Some(home) = dirs::home_dir() {
        assert!(Cache::new(home).clear().is_err());
    }
    #[cfg(unix)]
    {
        let link = dir.path().join("alias");
        std::os::unix::fs::symlink("/", &link).unwrap();
        assert!(Cache::new(link).clear().is_err());
    }
    let file = dir.path().join("ordinary-file");
    std::fs::write(&file, "content").unwrap();
    assert!(Cache::new(&file).records().is_err());
    assert!(
        Cache::new(&file)
            .save_response(&source_key(b"x"), &response())
            .is_err()
    );
    assert!(Cache::new(file).clear().is_err());
    let options = RequestOptions {
        model: "".into(),
        language: "".into(),
        diarize_model: "".into(),
        smart_format: false,
        utterances: false,
        punctuate: false,
        terms: vec![],
    };
    assert_eq!(options.query_pairs(), [("model", "nova-3")]);
    assert!(Cache::default_directory().ends_with("deepgram-transcribe"));
}
