//! Labels support MiniJinja substitutions like `{owner.name}` and `{rows | count}`.
//! Widgets bind to the result, columns to the selected record.

use std::fmt::Write;

use anyhow::{Context, Result, bail, ensure};
use forskap_api::plugin::{Column, MAX_LABEL_BYTES as MAX_LABEL, Widget, validate_label};
use minijinja::{
    Environment, Error, ErrorKind, UndefinedBehavior,
    syntax::SyntaxConfig,
    value::{Serde, Value as TemplateValue, ValueKind},
};
use serde_json::Value;

use crate::style;

const MAX_TEXT: usize = 8 * 1024 * 1024;

pub fn render(widgets: &[Widget], data: &Value) -> Result<()> {
    let width = terminal_size::terminal_size_of(std::io::stdout())
        .map_or(usize::MAX, |(w, _)| usize::from(w.0));
    let text = view(widgets, data, width)?;
    if !text.is_empty() {
        outln!("{text}")?;
    }
    Ok(())
}

fn view(widgets: &[Widget], data: &Value, width: usize) -> Result<String> {
    if widgets.is_empty() {
        return Ok(serde_json::to_string_pretty(data)?);
    }
    let mut view = View {
        text: String::new(),
        width,
        templates: 0,
        context: None,
        cells: 0,
    };
    view.stack(widgets, data, 0)?;
    view.text.pop(); // outln! supplies the final newline.
    Ok(view.text)
}

struct View {
    text: String,
    width: usize,
    templates: usize,
    context: Option<TemplateValue>,
    cells: usize,
}

impl View {
    fn line(&mut self, line: impl std::fmt::Display) -> Result<()> {
        writeln!(self.text, "{line}")?;
        ensure!(self.text.len() <= MAX_TEXT, "widget output exceeds 8 MiB");
        Ok(())
    }

    fn label(&mut self, source: &str, data: &Value) -> Result<String> {
        validate_label(source, |name| data.get(name).is_some())?;
        if !source.contains('{') {
            return Ok(plain(source));
        }
        self.templates += 1;
        ensure!(self.templates <= 64, "too many widget templates");
        let context = self
            .context
            .get_or_insert_with(|| TemplateValue::from(Serde(data)));
        let mut buf = [0; MAX_LABEL];
        let mut writer = &mut buf[..];
        LABELS
            .template_from_str(source)?
            .render_captured_to(context.clone(), &mut writer)
            .context("cannot render widget label")?;
        let len = MAX_LABEL - writer.len();
        Ok(plain(std::str::from_utf8(&buf[..len])?))
    }

    fn stack(&mut self, widgets: &[Widget], data: &Value, depth: usize) -> Result<()> {
        ensure!(depth <= 16, "widgets nested too deeply");
        for widget in widgets {
            let label = self.label(&widget.label, data)?;
            let value = field(data, &widget.field);
            match widget.kind.as_str() {
                "message" | "summary" | "section" => {
                    let mut text = label;
                    if !widget.field.is_empty() {
                        if !text.is_empty() {
                            text.push_str(": ");
                        }
                        text.push_str(&paint(formatted(value, &widget.format)?, &widget.format));
                    }
                    match widget.kind.as_str() {
                        "section" => {
                            if !text.is_empty() {
                                self.line(style::heading(&text))?;
                            }
                            self.stack(&widget.children, data, depth + 1)?;
                        }
                        "summary" => self.line(style::strong(&text))?,
                        _ => self.line(text)?,
                    }
                }
                "table" | "details" => {
                    if !label.is_empty() {
                        self.line(style::heading(&label))?;
                    }
                    self.columns(widget, data, value)?;
                }
                kind => bail!("unknown widget kind {kind:?}"),
            }
        }
        Ok(())
    }

    fn detail(&mut self, name: &str, value: &Value, format: &str) -> Result<()> {
        let text = formatted(value, format)?;
        let split = name.chars().count() + 2 + text.chars().count() > self.width;
        let sep = if split { "\n" } else { " " };
        let label = format!("{name}:");
        self.line(format_args!(
            "{}{sep}{}",
            style::muted(&label),
            paint(text, format)
        ))
    }

    fn columns(&mut self, widget: &Widget, data: &Value, value: &Value) -> Result<()> {
        let columns = &widget.columns;
        if widget.kind == "details" && columns.is_empty() {
            for (name, value) in value.as_object().context("details need a record")? {
                self.detail(&plain(name), value, "")?;
            }
            return Ok(());
        }
        ensure!(
            (1..=64).contains(&columns.len()),
            "expected 1 to 64 columns"
        );
        let mut labels = Vec::new();
        for col in columns {
            ensure!(col.field.len() <= 256, "column field too long");
            labels.push(if col.label.is_empty() {
                plain(&col.field)
            } else {
                self.label(&col.label, data)?
            });
        }
        if widget.kind == "details" {
            return self.details(columns, &labels, value);
        }
        let rows = value.as_array().context("table needs a list")?;
        self.cells += rows.len() * columns.len();
        ensure!(self.cells <= 100_000, "too many table cells");
        if rows.is_empty() {
            return self.line(style::muted("(no rows)"));
        }

        // Measure before painting. Stack wide rows without dropping columns.
        let mut widths: Vec<_> = labels.iter().map(|s| s.chars().count()).collect();
        let mut bytes = 0;
        for row in rows {
            for (col, width) in columns.iter().zip(&mut widths) {
                let cell = formatted(field(row, &col.field), &col.format)?;
                bytes += cell.len();
                ensure!(bytes <= MAX_TEXT, "table exceeds 8 MiB");
                *width = (*width).max(cell.chars().count());
            }
        }
        let width = widths.iter().sum::<usize>() + 2 * (columns.len() - 1);
        if width > self.width {
            for (index, row) in rows.iter().enumerate() {
                if index != 0 {
                    self.line("")?;
                }
                self.details(columns, &labels, row)?;
            }
            return Ok(());
        }

        ensure!(
            width <= MAX_TEXT / (rows.len() + 1),
            "padded table exceeds 8 MiB"
        );
        let mut line = String::new();
        for (label, width) in labels.iter().zip(&widths) {
            write!(line, "{label:<width$}  ")?;
        }
        self.line(style::heading(line.trim_end()))?;
        for row in rows {
            line.clear();
            for (col, width) in columns.iter().zip(&widths) {
                let cell = formatted(field(row, &col.field), &col.format)?;
                match col.format.as_str() {
                    "state" => write!(line, "{:<width$}  ", style::state(&cell))?,
                    "duration" | "signed_duration" => write!(line, "{cell:>width$}  ")?,
                    _ => write!(line, "{cell:<width$}  ")?,
                }
            }
            self.line(line.trim_end())?;
        }
        Ok(())
    }

    fn details(&mut self, columns: &[Column], labels: &[String], row: &Value) -> Result<()> {
        for (col, label) in columns.iter().zip(labels) {
            self.detail(label, field(row, &col.field), &col.format)?;
        }
        Ok(())
    }
}

static LABELS: std::sync::LazyLock<Environment<'static>> = std::sync::LazyLock::new(|| {
    let mut env = Environment::empty();
    env.set_syntax(
        SyntaxConfig::builder()
            .variable_delimiters("{", "}")
            .build()
            .expect("valid v0 delimiters"),
    );
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.set_fuel(Some(8192));
    env.set_recursion_limit(16);
    env.add_filter("count", |value: TemplateValue| {
        if value.kind() != ValueKind::Seq {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                "count needs a list",
            ));
        }
        Ok(value.len().unwrap_or_default())
    });
    env.add_filter("unescaped", |value: TemplateValue| value);
    env.set_formatter(|out, state, value| match value.kind() {
        ValueKind::None => Ok(()),
        ValueKind::Bool => {
            out.write_str(if value.is_true() { "true" } else { "false" })?;
            Ok(())
        }
        ValueKind::String | ValueKind::Number => minijinja::escape_formatter(out, state, value),
        _ => Err(Error::new(
            ErrorKind::InvalidOperation,
            "widget labels require scalar fields",
        )),
    });
    env
});

fn field<'a>(data: &'a Value, path: &str) -> &'a Value {
    if path.is_empty() {
        return data;
    }
    path.split('.').fold(data, |v, key| &v[key])
}

// Only the host's palette may emit terminal controls.
fn plain(text: &str) -> String {
    text.replace(char::is_control, " ")
}

fn paint(cell: String, format: &str) -> String {
    if format == "state" {
        style::state(&cell).to_string()
    } else {
        cell
    }
}

fn formatted(value: &Value, format: &str) -> Result<String> {
    if value.is_null() {
        return Ok("?".into());
    }
    if matches!(format, "duration" | "signed_duration")
        && let Some(nanos) = value.as_i64()
    {
        let minutes = nanos.unsigned_abs() / 60_000_000_000;
        let sign = if nanos < 0 {
            "-"
        } else if format == "signed_duration" {
            "+"
        } else {
            ""
        };
        return Ok(format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60));
    }
    let text = match value {
        Value::String(s) if format == "date" => chrono::DateTime::parse_from_rfc3339(s)
            .map(|date| date.date_naive().to_string())
            .unwrap_or_else(|_| plain(s)),
        Value::String(s) => plain(s),
        _ => plain(&value.to_string()),
    };
    ensure!(text.len() <= 16 * 1024, "widget field too long");
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn widgets(spec: Value) -> Vec<Widget> {
        serde_json::from_value(spec).unwrap()
    }

    #[test]
    fn daily_metrics_keeps_local_dates_and_service_strings() {
        let spec = widgets(json!([
            {"kind":"table", "field":"days", "columns":[
                {"label":"DATE", "field":"date", "format":"date"},
                {"label":"WORKED", "field":"worked", "format":"duration"},
                {"label":"TARGET", "field":"target", "format":"duration"}
            ]},
            {"kind":"summary", "label":"Deviation", "field":"deviation", "format":"signed_duration"}
        ]));
        let data = json!({"days":[
            {"date":"2026-03-01T00:00:00+01:00", "worked":"08:01", "target":"08:00"},
            {"date":"2026-03-02", "worked":null}
        ], "deviation":"-01:10"});
        assert_eq!(
            view(&spec, &data, 26).unwrap(),
            "DATE        WORKED  TARGET\n2026-03-01   08:01   08:00\n2026-03-02       ?       ?\nDeviation: -01:10"
        );
        let empty = json!({"days":[], "deviation":"01:00"});
        assert_eq!(
            view(&spec, &empty, 80).unwrap(),
            "(no rows)\nDeviation: 01:00"
        );
    }

    #[test]
    fn section_children_and_labels_share_the_result() {
        let spec = widgets(json!([{
            "kind":"section", "label":"{team.name} <{team.jobs | count}>",
            "children":[
                {"kind":"message", "label":"Welcome {team.name}"},
                {"kind":"details", "field":"owner", "columns":[
                    {"label":"{team.name} ID", "field":"id"}, {"label":"Enabled", "field":"enabled"}
                ]}
            ]
        }]));
        let data =
            json!({"team":{"name":"A&B", "jobs":[1,2]}, "owner":{"id":u64::MAX, "enabled":false}});
        assert_eq!(
            view(&spec, &data, 80).unwrap(),
            "A&B <2>\nWelcome A&B\nA&B ID: 18446744073709551615\nEnabled: false"
        );
    }

    #[test]
    fn narrow_tables_keep_all_fields_and_state_color_does_not_change_layout() {
        let spec = widgets(json!([{"kind":"table", "field":"rows", "columns":[
            {"label":"STATE", "field":"status", "format":"state"},
            {"label":"JOB", "field":"job"}
        ]}]));
        let data = json!({"rows":[{"status":"ok", "job":"one"}, {"status":"error", "job":"two"}]});
        assert_eq!(
            view(&spec, &data, 9).unwrap(),
            "STATE: ok\nJOB: one\n\nSTATE:\nerror\nJOB: two"
        );
        assert_eq!(
            view(&spec, &data, 10).unwrap(),
            "STATE  JOB\nok     one\nerror  two"
        );
        style::force(true);
        let colored = view(&spec, &data, 10).unwrap();
        style::force(false);
        assert_eq!(
            colored,
            "\x1b[1mSTATE  JOB\x1b[0m\n\x1b[32mok   \x1b[0m  one\n\x1b[31merror\x1b[0m  two"
        );
    }

    #[test]
    fn signed_nanoseconds_do_not_overflow_or_wrap_at_a_day() {
        for (nanos, expected) in [
            (0, "+00:00"),
            (90_060_000_000_000, "+25:01"),
            (-60_000_000_000, "-00:01"),
            (i64::MIN, "-2562047:47"),
        ] {
            assert_eq!(
                formatted(&json!(nanos), "signed_duration").unwrap(),
                expected
            );
        }
        assert_eq!(
            formatted(&json!(60_000_000_000_i64), "duration").unwrap(),
            "00:01"
        );
    }

    #[test]
    fn plugin_text_cannot_inject_terminal_controls_or_new_lines() {
        let spec = widgets(json!([{"kind":"message", "label":"\x1b{title}", "field":"note"}]));
        let data = json!({"title":"a\rb", "note":"c\nd\u{9b}"});
        assert_eq!(view(&spec, &data, 80).unwrap(), " a b: c d ");
    }

    #[test]
    fn template_substitutions_keep_scalar_values_and_bound_expansion() {
        let data = json!({"id":u64::MAX,"text":"<a&b>","absent":null,"flag":true,"long":"x".repeat(MAX_LABEL)});
        let render = |label| {
            let spec = widgets(json!([{"kind":"message", "label":label}]));
            view(&spec, &data, 80)
        };
        assert_eq!(
            render("{id} {text | unescaped} {flag}{absent}").unwrap(),
            "18446744073709551615 <a&b> true"
        );
        assert_eq!(render("{long}").unwrap().len(), MAX_LABEL);
        assert!(render("a{long}").is_err());
    }

    #[test]
    fn rejects_recursive_malformed_and_oversized_templates() {
        let data = json!({"x":"x".repeat(MAX_LABEL)});
        for label in [
            "{{ call label }}",
            "{{ for n in x }}{n}{{ endfor }}",
            "{missing}",
            "{x * 100000000}",
            "{x | count}",
            "{x | unknown}",
            "{% for item in x %}",
            "{x.missing}",
            "{x",
            "{x}\\",
            "{x}{x | unescaped}",
        ] {
            let spec = widgets(json!([{"kind":"message", "label":label}]));
            assert!(view(&spec, &data, 80).is_err(), "{label}");
        }
    }

    #[test]
    fn bounds_padding_even_when_the_input_is_small() {
        let spec = widgets(json!([{"kind":"table", "columns":[{"field":"x"}, {"field":"y"}]}]));
        let mut rows = vec![json!({"x":"a", "y":1}); 1024];
        rows[0]["x"] = json!("x".repeat(8192));
        let error = view(&spec, &Value::Array(rows), usize::MAX).unwrap_err();
        assert!(error.to_string().contains("padded table"));
    }

    #[test]
    fn rejects_invalid_views_and_excessive_nesting() {
        for spec in [
            json!({"kind":"other"}),
            json!({"kind":"table"}),
            json!({"kind":"table", "field":"missing", "columns":[{"field":"x"}]}),
        ] {
            assert!(view(&widgets(json!([spec])), &json!({}), 80).is_err());
        }
        let mut stack = Vec::new();
        for _ in 0..18 {
            stack = vec![Widget {
                kind: "section".into(),
                children: stack,
                ..Widget::default()
            }];
        }
        assert!(view(&stack, &Value::Null, 80).is_err());
    }

    #[test]
    fn no_widgets_falls_back_to_pretty_json() {
        let data = json!({"value":"<plain>"});
        assert_eq!(
            view(&[], &data, 1).unwrap(),
            "{\n  \"value\": \"<plain>\"\n}"
        );
    }
}
