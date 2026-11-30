use deepgram_transcription::{
    Response,
    timeline::{Range, Timeline},
    transcript_json::{Meta, format},
};
use serde_json::json;

fn trimmed() -> Timeline {
    let range = |start, end| Range { start, end };
    Timeline {
        source_duration: 60.0,
        kept: Some(vec![range(0.0, 5.0), range(10.0, 12.0), range(40.0, 60.0)]),
    }
}

#[test]
fn times_map_back_to_the_range_that_holds_their_audio() {
    let timeline = trimmed();
    for (at, start, end) in [
        (0.0, 0.0, 0.0),
        (4.0, 4.0, 4.0),
        // A joint belongs to the range that begins or ends there.
        (5.0, 10.0, 5.0),
        (6.5, 11.5, 11.5),
        (7.0, 40.0, 12.0),
        (99.0, 60.0, 60.0),
        (-1.0, 0.0, 0.0),
    ] {
        assert_eq!(timeline.start(at), start, "start of {at}");
        assert_eq!(timeline.end(at), end, "end of {at}");
    }
    let identity = Timeline::default();
    assert_eq!(identity.start(1.23456789), 1.234568);
    assert_eq!(identity.end(2.0), 2.0);
    assert_eq!(identity.span(1.0, 2.0), (1.0, 2.0));
    assert!(!identity.trimmed() && timeline.trimmed());
}

#[test]
fn words_never_cover_removed_audio() {
    let timeline = trimmed();
    for (span, expected) in [
        ((1.0, 2.0), (1.0, 2.0)),
        ((4.5, 5.0), (4.5, 5.0)),
        ((5.0, 5.5), (10.0, 10.5)),
        ((4.0, 5.5), (4.0, 5.0)),
        ((4.8, 5.5), (10.0, 10.5)),
        ((4.9, 8.5), (10.0, 12.0)),
        ((5.0, 5.0), (10.0, 10.0)),
    ] {
        assert_eq!(timeline.span(span.0, span.1), expected, "{span:?}");
    }
}

#[test]
fn stored_timelines_omit_what_is_unknown() {
    assert_eq!(
        serde_json::to_value(Timeline::default()).unwrap(),
        json!({})
    );
    let timeline = trimmed();
    let stored = serde_json::to_value(&timeline).unwrap();
    assert_eq!(stored["kept"][1], json!({"start": 10.0, "end": 12.0}));
    assert_eq!(
        serde_json::from_value::<Timeline>(stored).unwrap(),
        timeline
    );
}

fn response() -> Response {
    serde_json::from_value(json!({
        "metadata": {"request_id": "request", "duration": 27, "channels": 1},
        "results": {
            "channels": [{"alternatives": [{"transcript": "Tom & <Ann>", "words": [
                {"word": "tom", "punctuated_word": "Tom\u{2028}", "start": 0.5, "end": 1, "confidence": 0.99, "speaker": 0},
                {"word": "ann", "start": 4.8, "end": 5.5, "speaker": 1}
            ]}]}],
            "utterances": [{"start": 0.5, "end": 5.5, "confidence": 1e-7, "speaker": 0, "transcript": "Tom", "words": [
                {"word": "ann", "start": 4.8, "end": 5.5}
            ]}]
        }
    }))
    .unwrap()
}

#[test]
fn responses_are_mapped_without_changing_the_billed_duration() {
    let mapped = response().on_timeline(&trimmed());
    let words = &mapped.results.channels[0].alternatives[0].words;
    assert_eq!((words[1].start, words[1].end), (10.0, 10.5));
    let utterance = &mapped.results.utterances.as_ref().unwrap()[0];
    assert_eq!((utterance.start, utterance.end), (0.5, 10.5));
    assert_eq!(utterance.words[0].start, 10.0);
    assert_eq!(mapped.metadata.duration, 27.0);
}

#[test]
fn documents_keep_their_exact_bytes() {
    let meta = Meta {
        filename: "a<b>.wav".into(),
        file_size: 1234,
        model: "nova-3".into(),
        language: "en".into(),
        diarized: true,
        cache_hit: false,
        cost_usd: Some(0.0023333333333333335),
        timeline: trimmed(),
    };
    let mapped = response().on_timeline(&meta.timeline);
    let document = String::from_utf8(format(&mapped, &meta).unwrap()).unwrap();
    assert_eq!(
        document,
        r#"{
  "schema": 1,
  "source": {
    "filename": "a\u003cb\u003e.wav",
    "size_bytes": 1234
  },
  "request_id": "request",
  "model": "nova-3",
  "language": "en",
  "diarized": true,
  "duration": 60,
  "transcribed_duration": 27,
  "cache_hit": false,
  "cost_estimate_usd": 0.0023333333333333335,
  "kept_ranges": [
    {
      "start": 0,
      "end": 5
    },
    {
      "start": 10,
      "end": 12
    },
    {
      "start": 40,
      "end": 60
    }
  ],
  "transcript": "Tom \u0026 \u003cAnn\u003e",
  "words": [
    {
      "word": "tom",
      "punctuated_word": "Tom\u2028",
      "start": 0.5,
      "end": 1,
      "confidence": 0.99,
      "speaker": 0
    },
    {
      "word": "ann",
      "punctuated_word": "",
      "start": 10,
      "end": 10.5,
      "confidence": 0,
      "speaker": 1
    }
  ],
  "utterances": [
    {
      "start": 0.5,
      "end": 10.5,
      "confidence": 1e-7,
      "speaker": 0,
      "transcript": "Tom"
    }
  ]
}
"#
    );

    let undiarized = Meta {
        diarized: false,
        cost_usd: None,
        timeline: Timeline::default(),
        ..meta.clone()
    };
    let document: serde_json::Value =
        serde_json::from_slice(&format(&response(), &undiarized).unwrap()).unwrap();
    assert!(document["words"][0]["speaker"].is_null());
    assert!(document["kept_ranges"].is_null());
    assert!(document["cost_estimate_usd"].is_null());
    assert_eq!(document["duration"], 27.0);

    let silent = Meta {
        cost_usd: Some(1e21),
        timeline: Timeline {
            source_duration: 0.0,
            kept: Some(vec![]),
        },
        ..meta
    };
    let document = format(&Response::default(), &silent).unwrap();
    let document = String::from_utf8(document).unwrap();
    for expected in [
        r#""request_id": """#,
        r#""kept_ranges": [],"#,
        r#""words": [],"#,
        r#""transcribed_duration": 0,"#,
        r#""cost_estimate_usd": 1e+21,"#,
    ] {
        assert!(document.contains(expected), "{document}");
    }
    let escaped = Meta {
        filename: "quote\" tab\t".into(),
        ..silent
    };
    let document = format(&Response::default(), &escaped).unwrap();
    assert!(
        String::from_utf8(document)
            .unwrap()
            .contains(r#""quote\" tab\t""#)
    );
}
