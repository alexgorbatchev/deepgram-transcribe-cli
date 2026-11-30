use crate::timeline::Timeline;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Persisted API response. Unmodeled provider fields survive cache rewrites, and
/// fields the provider leaves out are read as empty.
/// Optional speaker labels remain absent when diarization did not run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Response {
    #[serde(deserialize_with = "null_default")]
    pub metadata: Metadata,
    #[serde(deserialize_with = "null_default")]
    pub results: Results,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Metadata {
    #[serde(deserialize_with = "null_default")]
    pub request_id: String,
    #[serde(deserialize_with = "null_default")]
    pub duration: f64,
    #[serde(deserialize_with = "null_default")]
    pub channels: u32,
    #[serde(deserialize_with = "null_default")]
    pub models: Vec<String>,
    pub created: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Results {
    #[serde(deserialize_with = "null_default")]
    pub channels: Vec<Channel>,
    pub utterances: Option<Vec<Utterance>>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Channel {
    #[serde(deserialize_with = "null_default")]
    pub alternatives: Vec<Alternative>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Alternative {
    #[serde(deserialize_with = "null_default")]
    pub transcript: String,
    pub confidence: Option<f64>,
    #[serde(deserialize_with = "null_default")]
    pub words: Vec<Word>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Utterance {
    #[serde(deserialize_with = "null_default")]
    pub start: f64,
    #[serde(deserialize_with = "null_default")]
    pub end: f64,
    #[serde(deserialize_with = "null_default")]
    pub transcript: String,
    pub speaker: Option<u32>,
    pub speaker_confidence: Option<f64>,
    pub confidence: Option<f64>,
    pub channel: Option<u32>,
    #[serde(deserialize_with = "null_default")]
    pub words: Vec<Word>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Word {
    #[serde(deserialize_with = "null_default")]
    pub word: String,
    #[serde(deserialize_with = "null_default")]
    pub start: f64,
    #[serde(deserialize_with = "null_default")]
    pub end: f64,
    pub speaker: Option<u32>,
    pub speaker_confidence: Option<f64>,
    pub confidence: Option<f64>,
    pub punctuated_word: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Response {
    /// A copy with every word and utterance time mapped from the uploaded audio
    /// to the original recording. A word never covers removed audio; an
    /// utterance keeps its own start and end, so it covers the gaps between the
    /// ranges it spans. `metadata.duration` stays the length of the uploaded
    /// audio, which is what Deepgram bills.
    #[must_use]
    pub fn on_timeline(&self, timeline: &Timeline) -> Self {
        let mut mapped = self.clone();
        let place = |words: &mut [Word]| {
            for word in words {
                (word.start, word.end) = timeline.span(word.start, word.end);
            }
        };
        for channel in &mut mapped.results.channels {
            for alternative in &mut channel.alternatives {
                place(&mut alternative.words);
            }
        }
        for utterance in mapped.results.utterances.iter_mut().flatten() {
            utterance.start = timeline.start(utterance.start);
            utterance.end = timeline.end(utterance.end);
            place(&mut utterance.words);
        }
        mapped
    }
}

pub(crate) fn null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}
