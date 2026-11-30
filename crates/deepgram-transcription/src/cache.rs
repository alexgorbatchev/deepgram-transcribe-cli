use crate::{Error, RequestOptions, Response, io, timeline::Timeline, transcript::null_default};
use chrono::{DateTime, Datelike, FixedOffset};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub fn source_key(audio: &[u8]) -> String {
    hex::encode(Sha256::digest(audio))
}

/// Identifies a request by its audio, its options and `preparation`, which
/// describes how the audio was prepared before upload
/// ([`crate::audio::PreprocessOptions::fingerprint`]): trimming changes what
/// Deepgram hears, so it changes the response.
///
/// Every field is hashed with its length in front of it, so no two different
/// requests hash the same bytes. Existing caches are keyed this way.
pub fn request_key(audio: &[u8], options: &RequestOptions, preparation: &str) -> String {
    let mut terms: Vec<&str> = options.terms.iter().map(|term| term.trim()).collect();
    terms.sort_unstable();
    let smart_format = options.smart_format.to_string();
    let count = terms.len().to_string();
    let fields = [
        audio,
        preparation.as_bytes(),
        options.model.as_bytes(),
        options.language.as_bytes(),
        options.diarize_model.as_bytes(),
        smart_format.as_bytes(),
        count.as_bytes(),
    ];
    let mut hash = Sha256::new();
    for field in fields
        .into_iter()
        .chain(terms.iter().map(|term| term.as_bytes()))
    {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field);
    }
    hex::encode(hash.finalize())
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JobRecord {
    pub request_id: String,
    pub filename: String,
    pub filepath: String,
    pub source_sha256: String,
    pub sha256: String,
    /// When the request was made, at its local offset.
    #[serde(with = "timestamp")]
    pub timestamp: Option<DateTime<FixedOffset>>,
    pub duration_seconds: f64,
    pub channels: u32,
    pub model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub language: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub diarize_model: String,
    /// Whether prepared audio was uploaded.
    pub preprocessed: bool,
    #[serde(
        deserialize_with = "null_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub terms: Vec<String>,
    pub cost_usd: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cost_is_actual: bool,
}

/// Stores a missing timestamp as year 1, as existing caches do.
mod timestamp {
    use super::*;
    use serde::{Deserializer, Serializer};

    const MISSING: &str = "0001-01-01T00:00:00Z";

    pub fn serialize<S: Serializer>(
        value: &Option<DateTime<FixedOffset>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(timestamp) => timestamp.serialize(serializer),
            None => serializer.serialize_str(MISSING),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<DateTime<FixedOffset>>, D::Error> {
        Ok(Option::<DateTime<FixedOffset>>::deserialize(deserializer)?
            .filter(|timestamp| timestamp.year() > 1))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    pub record: Option<JobRecord>,
    pub response: Option<Response>,
    /// How the uploaded audio relates to the original recording, so a cached
    /// response maps back exactly as a fresh one does. Responses saved before it
    /// was recorded have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline: Option<Timeline>,
}

impl Envelope {
    /// Whether the response's times cannot be placed on the original recording:
    /// prepared audio was uploaded without a record of what was cut.
    pub fn untimed(&self) -> bool {
        self.timeline.is_none()
            && self
                .record
                .as_ref()
                .is_some_and(|record| record.preprocessed)
    }
}

#[derive(Clone, Debug)]
pub struct Cache {
    directory: PathBuf,
}

impl Cache {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }
    pub fn directory(&self) -> &Path {
        &self.directory
    }
    pub fn default_directory() -> PathBuf {
        std::env::var_os("XDG_CACHE_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|home| home.join(".cache")))
            .unwrap_or_else(|| PathBuf::from(".cache"))
            .join("deepgram-transcribe")
    }

    fn path(&self, key: &str) -> Result<PathBuf, Error> {
        if !valid_key(key) {
            return Err(Error::Invalid(
                "cache key must be 64 lowercase hexadecimal characters".into(),
            ));
        }
        Ok(self.directory.join(format!("{key}.json")))
    }

    pub fn envelope(&self, key: &str) -> Result<Envelope, Error> {
        let path = self.path(key)?;
        let data =
            fs::read(&path).map_err(|error| io(format!("reading {}", path.display()), error))?;
        let value: serde_json::Value = serde_json::from_slice(&data)?;
        let present = |name| value.get(name).is_some_and(|field| !field.is_null());
        if !present("record") && !present("response") && (present("metadata") || present("results"))
        {
            return Ok(Envelope {
                response: Some(serde_json::from_value(value)?),
                ..Envelope::default()
            });
        }
        let mut envelope: Envelope = serde_json::from_value(value)?;
        if let Some(record) = &mut envelope.record
            && record.sha256.is_empty()
        {
            record.sha256 = key.into();
        }
        Ok(envelope)
    }

    pub fn response(&self, key: &str) -> Result<Response, Error> {
        self.envelope(key)?.response.ok_or_else(|| {
            Error::Missing(format!(
                "cache entry {key} contains no transcription response"
            ))
        })
    }

    pub fn save(&self, key: &str, envelope: &Envelope) -> Result<(), Error> {
        let path = self.path(key)?;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(&self.directory)
            .map_err(|error| io("creating transcription cache", error))?;
        let mut file = tempfile::NamedTempFile::new_in(&self.directory)
            .map_err(|error| io("creating cache transaction", error))?;
        file.write_all(&serde_json::to_vec_pretty(envelope)?)
            .map_err(|error| io("writing cache transaction", error))?;
        // A new entry stays private; an existing one keeps its permissions.
        if let Ok(existing) = fs::metadata(&path) {
            file.as_file()
                .set_permissions(existing.permissions())
                .map_err(|error| io("keeping cache permissions", error))?;
        }
        file.as_file()
            .sync_all()
            .map_err(|error| io("syncing cache transaction", error))?;
        file.persist(&path)
            .map_err(|error| io(format!("publishing {}", path.display()), error.error))?;
        Ok(())
    }

    fn existing(&self, key: &str) -> Result<Envelope, Error> {
        match self.envelope(key) {
            Err(Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
                Ok(Envelope::default())
            }
            result => result,
        }
    }

    pub fn save_response(&self, key: &str, response: &Response) -> Result<(), Error> {
        let mut envelope = self.existing(key)?;
        envelope.response = Some(response.clone());
        self.save(key, &envelope)
    }

    pub fn save_record(&self, record: JobRecord) -> Result<(), Error> {
        let key = record.sha256.clone();
        let mut envelope = self.existing(&key)?;
        envelope.record = Some(record);
        self.save(&key, &envelope)
    }

    fn entries(&self) -> Result<Vec<String>, Error> {
        let entries = match fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io("reading transcription cache", error)),
        };
        let mut keys = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| io("reading cache entry", error))?;
            if !entry
                .file_type()
                .map_err(|error| io("reading cache entry type", error))?
                .is_file()
            {
                continue;
            }
            if let Some(key) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_suffix(".json"))
                && valid_key(key)
            {
                keys.push(key.to_owned());
            }
        }
        keys.sort();
        Ok(keys)
    }

    pub fn records(&self) -> Result<Vec<JobRecord>, Error> {
        let mut records: Vec<_> = self
            .entries()?
            .iter()
            .filter_map(|key| self.envelope(key).ok()?.record)
            .collect();
        records.sort_by(|left, right| {
            right
                .timestamp
                .cmp(&left.timestamp)
                .then_with(|| left.sha256.cmp(&right.sha256))
        });
        Ok(records)
    }

    pub fn response_count(&self) -> Result<usize, Error> {
        Ok(self
            .entries()?
            .iter()
            .filter(|key| {
                self.envelope(key)
                    .is_ok_and(|entry| entry.response.is_some())
            })
            .count())
    }

    pub fn find_source(&self, source: &str) -> Result<Envelope, Error> {
        let mut newest: Option<Envelope> = None;
        for key in self.entries()? {
            let Ok(envelope) = self.envelope(&key) else {
                continue;
            };
            let Some(record) = envelope.record.as_ref() else {
                continue;
            };
            if envelope.response.is_none()
                || (record.source_sha256 != source && record.sha256 != source)
            {
                continue;
            }
            let newer = newest
                .as_ref()
                .and_then(|newest| newest.record.as_ref())
                .is_none_or(|newest| record.timestamp > newest.timestamp);
            if newer {
                newest = Some(envelope);
            }
        }
        newest.ok_or_else(|| {
            Error::Missing(format!(
                "no cached job found matching source SHA {source:?}"
            ))
        })
    }

    pub fn find_request(&self, request: &str) -> Result<JobRecord, Error> {
        self.records()?
            .into_iter()
            .find(|record| record.request_id.eq_ignore_ascii_case(request.trim()))
            .ok_or_else(|| {
                Error::Missing(format!(
                    "no transcription job found matching request ID {request:?}"
                ))
            })
    }

    pub fn find_target(&self, target: &str) -> Result<JobRecord, Error> {
        if !Path::new(target).is_file() {
            return self.find_request(target);
        }
        let data = fs::read(target).map_err(|error| io(format!("reading {target}"), error))?;
        let key = source_key(&data);
        self.records()?
            .into_iter()
            .find(|record| record.source_sha256 == key || record.sha256 == key)
            .ok_or_else(|| {
                Error::Missing(format!(
                    "no transcription job found for audio file {target:?}"
                ))
            })
    }

    pub fn clear(&self) -> Result<usize, Error> {
        if self.directory.as_os_str().is_empty() {
            return Err(Error::Invalid("no cache directory was given".into()));
        }
        let canonical = match self.directory.canonicalize() {
            Ok(path) => path,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(io("resolving transcription cache", error)),
        };
        if canonical.parent().is_none()
            || dirs::home_dir()
                .and_then(|home| home.canonicalize().ok())
                .as_ref()
                == Some(&canonical)
        {
            return Err(Error::Invalid(format!(
                "refusing to clear {}",
                canonical.display()
            )));
        }
        let mut removed = 0;
        for key in self.entries()? {
            fs::remove_file(self.path(&key)?)
                .map_err(|error| io("removing cached transcription", error))?;
            removed += 1;
        }
        Ok(removed)
    }
}

fn valid_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
