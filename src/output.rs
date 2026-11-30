use cli_command_kit::{Mode, display_message};
use comfy_table::{ContentArrangement, ContentLineStyle, LineStyle, Table, TableStyle};
use std::io::{self, Write};

/// Columns used when output is not a terminal.
const FALLBACK_WIDTH: usize = 100;

const TABLE_STYLE: TableStyle = TableStyle::new()
    .top_border(LineStyle::new('┌', '─', '┬', '┐'))
    .header_lines(ContentLineStyle::new('│', '│', '│'))
    .header_separator(LineStyle::new('├', '─', '┼', '┤'))
    .content_lines(ContentLineStyle::new('│', '│', '│'))
    .bottom_border(LineStyle::new('└', '─', '┴', '┘'));

pub fn text(value: &str) -> String {
    display_message(value)
        .replace(['\n', '\r', '\t'], " ")
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

fn width() -> usize {
    match cli_command_kit::terminal_width() {
        0 => FALLBACK_WIDTH,
        width => width,
    }
}

/// Writes command output for people, or compactly for automated callers.
/// Results go to `out`; progress, warnings and errors go to `err`.
pub struct Printer<'a> {
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
    pub mode: Mode,
}

impl Printer<'_> {
    fn agent(&self) -> bool {
        self.mode == Mode::Agent
    }

    fn tagged(&mut self, tag: &str, message: &str) -> io::Result<()> {
        let message = text(message);
        if self.agent() {
            writeln!(self.err, "{tag}: {message}")
        } else {
            writeln!(self.err, "[{tag}] {message}")
        }
    }

    /// Reports progress.
    pub fn status(&mut self, message: &str) -> io::Result<()> {
        self.tagged("INFO", message)
    }

    /// Reports something that did not stop the command but changed its result.
    pub fn warn(&mut self, message: &str) -> io::Result<()> {
        self.tagged("WARN", message)
    }

    /// Reports that a requested change was completed.
    pub fn success(&mut self, message: &str) -> io::Result<()> {
        self.tagged("OK", message)
    }

    /// Reports why a command could not finish.
    pub fn fail(&mut self, message: &str) -> io::Result<()> {
        let tag = if self.agent() { "ERR" } else { "ERROR" };
        self.tagged(tag, message)
    }

    /// Suggests how to resolve a failure.
    pub fn hint(&mut self, message: &str) -> io::Result<()> {
        self.tagged("HINT", message)
    }

    /// Reports technical information that only helps an automated caller.
    pub fn detail(&mut self, message: &str) -> io::Result<()> {
        if self.agent() {
            self.tagged("INFO", message)?;
        }
        Ok(())
    }

    /// Lists items that belong to what was said last.
    pub fn bullets(&mut self, items: &[String]) -> io::Result<()> {
        let indent = if self.agent() { "" } else { "  " };
        for item in items {
            writeln!(self.err, "{indent}- {}", text(item))?;
        }
        Ok(())
    }

    /// Introduces a block of results for people.
    pub fn heading(&mut self, title: &str) -> io::Result<()> {
        if self.agent() {
            return Ok(());
        }
        writeln!(self.out, "{title}\n{}", "-".repeat(width()))
    }

    /// Separates blocks of results for people.
    pub fn blank(&mut self) -> io::Result<()> {
        if self.agent() {
            return Ok(());
        }
        writeln!(self.out)
    }

    /// Writes labels and values, aligned for people and as flat keys derived from
    /// the labels for automated callers.
    pub fn fields(&mut self, fields: &[(&str, String)]) -> io::Result<()> {
        let widest = fields
            .iter()
            .map(|(label, _)| label.len())
            .max()
            .unwrap_or_default();
        for (label, value) in fields {
            let value = text(value);
            if self.agent() {
                writeln!(self.out, "{}: {value}", key(label))?;
            } else {
                let padding = " ".repeat(widest - label.len());
                writeln!(self.out, "{label}:{padding}  {value}")?;
            }
        }
        Ok(())
    }

    /// Writes a bordered table for people and tab-separated lines for automated
    /// callers.
    pub fn table(&mut self, headers: &[&str], rows: &[Vec<String>]) -> io::Result<()> {
        let rows = rows
            .iter()
            .map(|row| row.iter().map(|value| text(value)).collect::<Vec<_>>());
        if self.agent() {
            let keys: Vec<_> = headers.iter().map(|header| key(header)).collect();
            writeln!(self.out, "{}", keys.join("\t"))?;
            for row in rows {
                writeln!(self.out, "{}", row.join("\t"))?;
            }
            return Ok(());
        }
        let mut table = Table::new();
        table
            .load_style(TABLE_STYLE)
            .set_content_arrangement(ContentArrangement::Dynamic)
            .set_width(width().try_into().unwrap_or(u16::MAX))
            .set_header(headers.iter().map(|header| header.to_uppercase()));
        for row in rows {
            table.add_row(row);
        }
        writeln!(self.out, "{table}")
    }
}

/// The key an automated caller reads for a label: `Request ID` is `request_id`.
fn key(label: &str) -> String {
    label.to_lowercase().replace(' ', "_")
}

/// Renders a byte count the way a person would read it.
pub fn file_size(bytes: u64) -> String {
    const UNIT: u64 = 1024;
    if bytes < UNIT {
        return format!("{bytes} B");
    }
    let (mut divisor, mut prefixes) = (UNIT, "KMGTPE".chars());
    let mut prefix = prefixes.next().expect("a unit");
    while bytes / divisor >= UNIT {
        divisor *= UNIT;
        prefix = prefixes.next().expect("u64 never exceeds exbibytes");
    }
    format!("{:.1} {prefix}B", bytes as f64 / divisor as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_keys_are_rendered() {
        for (bytes, expected) in [
            (1023, "1023 B"),
            (1024, "1.0 KB"),
            (1_572_864, "1.5 MB"),
            (u64::MAX, "16.0 EB"),
        ] {
            assert_eq!(file_size(bytes), expected);
        }
        assert_eq!(key("Request ID"), "request_id");
    }
}
