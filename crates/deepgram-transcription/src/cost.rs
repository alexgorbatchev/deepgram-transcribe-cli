use crate::RequestOptions;

/// Stands in for an estimate of a model without a published rate.
pub const UNKNOWN: &str = "unknown";

/// Published prerecorded pay-as-you-go rates, verified at deepgram.com/pricing.
/// Negotiated rates and unsupported model estimates remain unknown.
pub fn estimate_usd(duration: f64, channels: u32, options: &RequestOptions) -> Option<f64> {
    if !duration.is_finite() || duration < 0.0 {
        return None;
    }
    let model = options.effective_model().to_lowercase();
    let mut rate = if model.starts_with("nova-3") {
        if options.language.trim().eq_ignore_ascii_case("multi") {
            0.0052
        } else {
            0.0043
        }
    } else if model.starts_with("whisper") {
        0.0048
    } else {
        return None;
    };
    if !options.keyterms().is_empty() {
        rate += 0.0013;
    }
    Some(duration / 60.0 * f64::from(channels.max(1)) * rate)
}

/// [`estimate_usd`] formatted for display.
pub fn estimate(duration: f64, channels: u32, options: &RequestOptions) -> Option<String> {
    estimate_usd(duration, channels, options).map(format_usd)
}

/// Formats a cost in US dollars the way estimates are shown.
pub fn format_usd(cost: f64) -> String {
    format!("${cost:.3}")
}
