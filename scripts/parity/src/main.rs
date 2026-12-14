//! Turns parity.yaml, rockchat's feature parity with the official Rocket.Chat
//! client, into one web page: `index.html` in the output folder.
//!
//!     cargo run -p parity -- parity.yaml site
//!
//! CI runs it when parity.yaml changes on main and publishes the folder
//! (.github/workflows/parity.yml). A mistake in the file (an unknown status,
//! a feature with no status for a platform) stops it with an error naming
//! the feature, so a broken file never replaces the page.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use serde::Deserialize;

const CSS: &str = include_str!("../page.css");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Category {
    category: String,
    features: Vec<Feature>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Feature {
    name: String,
    /// Whether rockchat has it, on every platform it runs on.
    status: Status,
    /// Whether the official client has it: yes when left out, as it has
    /// nearly everything; no for rockchat's own features.
    official: Option<Status>,
}

#[derive(Deserialize, Clone, Copy, PartialEq)]
enum Status {
    #[serde(rename = "yes")]
    Yes,
    #[serde(rename = "no")]
    No,
    /// Not planned: out of scope.
    #[serde(rename = "never")]
    Never,
}

impl Status {
    /// The cell's class (page.css) and its text.
    fn cell(self) -> (&'static str, &'static str) {
        match self {
            Status::Yes => ("yes", "Yes"),
            Status::No => ("no", "No"),
            Status::Never => ("never", "Not planned"),
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [input, output] = args.as_slice() else {
        eprintln!("usage: parity <parity.yaml> <output folder>");
        return ExitCode::FAILURE;
    };
    match run(input.into(), output.into()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("parity: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(input: PathBuf, output: PathBuf) -> Result<(), String> {
    let text = std::fs::read_to_string(&input)
        .map_err(|e| format!("can't read {}: {e}", input.display()))?;
    let categories: Vec<Category> =
        serde_saphyr::from_str(&text).map_err(|e| format!("{}: {e}", input.display()))?;
    let html = page(&categories)?;
    std::fs::create_dir_all(&output)
        .map_err(|e| format!("can't make {}: {e}", output.display()))?;
    let path = output.join("index.html");
    std::fs::write(&path, html).map_err(|e| format!("can't write {}: {e}", path.display()))?;
    let features: usize = categories.iter().map(|c| c.features.len()).sum();
    println!("{}: {features} features", path.display());
    Ok(())
}

fn page(categories: &[Category]) -> Result<String, String> {
    let mut rows = String::new();
    let mut count = 0;
    for category in categories {
        write!(
            rows,
            "<tbody><tr class=\"category\"><th colspan=\"3\">{}</th></tr>",
            escape(&category.category)
        )
        .unwrap();
        for feature in &category.features {
            let official = feature.official.unwrap_or(Status::Yes);
            if official == Status::Never {
                return Err(format!(
                    "\"{}\" ({}): official can only be yes or no",
                    feature.name, category.category
                ));
            }
            write!(
                rows,
                "<tr><td class=\"feature\">{}</td>",
                escape(&feature.name)
            )
            .unwrap();
            let (class, text) = feature.status.cell();
            write!(rows, "<td class=\"status {class}\">{text}</td>").unwrap();
            let (class, text) = official.cell();
            write!(rows, "<td class=\"status official {class}\">{text}</td>").unwrap();
            rows.push_str("</tr>");
            count += 1;
        }
        rows.push_str("</tbody>");
    }

    Ok(format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>rockchat · Feature parity</title>
<style>
{CSS}</style>
</head>
<body>
<div class="wrap">
<h1>Feature parity</h1>
<p class="lede">rockchat vs the official Rocket.Chat client · {count} features</p>
<table>
<thead>
<tr><th class="feature">Feature</th><th class="who">rockchat</th><th class="who official">Official</th></tr>
</thead>
{rows}
</table>
</div>
</body>
</html>
"#
    ))
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
