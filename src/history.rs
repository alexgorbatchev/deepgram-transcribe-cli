use crate::{Context, Error, clock, output::Printer};
use cli_command_kit::clap::ArgMatches;
use deepgram_transcription::{
    cache::{Cache, JobRecord},
    cost,
    markdown::format_seconds,
    service::Service,
};
use futures::{StreamExt, stream};
use tokio_util::sync::CancellationToken;

/// Shown for a job whose real charge Deepgram has not published yet.
const PENDING: &str = "not billed yet";

/// Fills in what Deepgram really charged for any record that still carries an
/// estimate, and saves the answer so it is asked for only once.
async fn refresh(
    records: Vec<JobRecord>,
    service: Option<Service>,
    cache: &Cache,
    printer: &mut Printer<'_>,
    cancel: &CancellationToken,
) -> Result<Vec<JobRecord>, Error> {
    let Some(service) = service else {
        return Ok(records);
    };
    let requests = records.into_iter().map(|mut record| {
        let service = service.clone();
        async move {
            let result = if record.cost_is_actual || record.request_id.is_empty() {
                None
            } else {
                Some(service.actual_cost(&record.request_id, cancel).await)
            };
            if let Some(Ok(cost)) = result.as_ref() {
                record.cost_usd = cost::format_usd(*cost);
                record.cost_is_actual = true;
            }
            (record, result)
        }
    });
    let mut outcomes = stream::iter(requests).buffered(8);
    let mut records = vec![];
    while let Some((record, result)) = outcomes.next().await {
        match result {
            Some(Ok(_)) => {
                if let Err(error) = cache.save_record(record.clone()) {
                    printer.warn(&format!(
                        "The billed cost for {} could not be saved: {error}",
                        record.request_id
                    ))?;
                }
            }
            Some(Err(deepgram_transcription::Error::Cancelled)) => {
                return Err(deepgram_transcription::Error::Cancelled.into());
            }
            Some(Err(error)) => printer.detail(&format!(
                "cost lookup failed for {}: {error}",
                record.request_id
            ))?,
            None => {}
        }
        records.push(record);
    }
    Ok(records)
}

pub async fn run(
    global: &ArgMatches,
    args: &ArgMatches,
    context: &Context,
    printer: &mut Printer<'_>,
    cancel: &CancellationToken,
) -> Result<(), Error> {
    let cache = context.cache(global);
    let service = context.service(global)?;
    match args.subcommand().expect("verb") {
        ("inspect", args) => {
            let target = args.get_one::<String>("target").expect("required");
            let record = cache.find_target(target).map_err(|error| {
                Error::hinted(
                    Error::context(format!("looking up {target:?}"), error.into()),
                    "Run `deepgram-transcribe job list` to see the recordings that have been transcribed.",
                )
            })?;
            let records = refresh(vec![record], service, &cache, printer, cancel).await?;
            inspect(&records[0], context, printer)
        }
        (_, args) => {
            let mut records = cache.records()?;
            if records.is_empty() {
                printer.status("No transcriptions have been made yet.")?;
                return Ok(());
            }
            let limit = *args.get_one::<i64>("limit").expect("default");
            if let Some(limit) = usize::try_from(limit).ok().filter(|limit| *limit > 0) {
                records.truncate(limit);
            }
            let records = refresh(records, service, &cache, printer, cancel).await?;
            list(&records, printer)
        }
    }
}

fn list(records: &[JobRecord], printer: &mut Printer<'_>) -> Result<(), Error> {
    let rows: Vec<_> = records
        .iter()
        .map(|record| {
            vec![
                record.timestamp.map_or_else(
                    || "unknown".into(),
                    |timestamp| clock::shown(&timestamp, &jiff::tz::TimeZone::UTC, false),
                ),
                record.filename.clone(),
                format_seconds(record.duration_seconds),
                record.channels.to_string(),
                record.model.clone(),
                if record.cost_is_actual {
                    record.cost_usd.clone()
                } else {
                    PENDING.into()
                },
                record.request_id.clone(),
            ]
        })
        .collect();
    printer.table(
        &[
            "Date",
            "File",
            "Duration",
            "Channels",
            "Model",
            "Cost",
            "Request ID",
        ],
        &rows,
    )?;
    printer.blank()?;

    let billed: Vec<_> = records
        .iter()
        .filter(|record| record.cost_is_actual)
        .collect();
    let total: f64 = billed
        .iter()
        .filter_map(|record| {
            let amount = record.cost_usd.trim().trim_start_matches('$');
            amount.parse::<f64>().ok()
        })
        .filter(|amount| amount.is_finite() && *amount >= 0.0)
        .sum();
    let duration: f64 = records.iter().map(|record| record.duration_seconds).sum();
    printer.fields(&[
        ("Transcriptions", records.len().to_string()),
        ("Total duration", format_seconds(duration)),
        (
            "Total billed",
            if billed.is_empty() {
                PENDING.into()
            } else if billed.len() == records.len() {
                format!("${total:.3}")
            } else {
                format!(
                    "${total:.3}, covering {} of {} transcriptions",
                    billed.len(),
                    records.len()
                )
            },
        ),
    ])?;
    Ok(())
}

fn inspect(record: &JobRecord, context: &Context, printer: &mut Printer<'_>) -> Result<(), Error> {
    printer.heading("Transcription details")?;
    let mut fields = vec![("File name", record.filename.clone())];
    if !record.filepath.is_empty() {
        fields.push(("Original path", record.filepath.clone()));
    }
    fields.push(("Request ID", record.request_id.clone()));
    if let Some(timestamp) = record.timestamp {
        fields.push((
            "Transcribed at",
            clock::shown(&timestamp, context.now.time_zone(), true),
        ));
    }
    fields.extend([
        ("Duration", format_seconds(record.duration_seconds)),
        ("Channels", record.channels.to_string()),
        ("Preprocessing requested", record.preprocessed.to_string()),
        ("Model", record.model.clone()),
        (
            // The diarizers disagree about where a speaker ends, so comparing
            // transcripts needs to know which one ran.
            "Speaker labels",
            if record.diarize_model.is_empty() {
                "not requested".into()
            } else {
                format!("{} diarizer", record.diarize_model)
            },
        ),
        (
            "Cost",
            if record.cost_is_actual {
                record.cost_usd.clone()
            } else if matches!(record.cost_usd.as_str(), "" | cost::UNKNOWN) {
                PENDING.into()
            } else {
                format!("{PENDING}, estimated at {}", record.cost_usd)
            },
        ),
    ]);
    printer.fields(&fields)?;
    Ok(())
}
