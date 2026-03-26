//! Syntax highlighting for code blocks using syntect.
//! Converts code strings to styled ratatui Lines.

use once_cell::sync::Lazy;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use syntect::easy::HighlightLines;
use syntect::highlighting::ThemeSet;
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

static SYNTAX_SET: Lazy<SyntaxSet> = Lazy::new(SyntaxSet::load_defaults_newlines);
static THEME_SET: Lazy<ThemeSet> = Lazy::new(ThemeSet::load_defaults);

fn syn_to_ratatui_color(c: syntect::highlighting::Color) -> Color {
    Color::Rgb(c.r, c.g, c.b)
}

/// Highlight `code` for the given language hint.
/// Returns one `Line` per source line with styled `Span`s.
/// Falls back to plain yellow if the language is unknown.
pub fn highlight_code(code: &str, lang: &str) -> Vec<Line<'static>> {
    let syntax = if lang.is_empty() {
        SYNTAX_SET.find_syntax_plain_text()
    } else {
        SYNTAX_SET
            .find_syntax_by_token(lang)
            .or_else(|| SYNTAX_SET.find_syntax_by_extension(lang))
            .unwrap_or_else(|| SYNTAX_SET.find_syntax_plain_text())
    };

    // Use "base16-ocean.dark" if available, otherwise first available theme
    let theme = THEME_SET
        .themes
        .get("base16-ocean.dark")
        .or_else(|| THEME_SET.themes.values().next())
        .expect("syntect has at least one built-in theme");

    let mut h = HighlightLines::new(syntax, theme);
    let mut lines = Vec::new();

    for line_str in LinesWithEndings::from(code) {
        match h.highlight_line(line_str, &SYNTAX_SET) {
            Ok(ranges) => {
                let spans: Vec<Span<'static>> = ranges
                    .iter()
                    .map(|(style, text)| {
                        let trimmed = text.trim_end_matches('\n').to_string();
                        let fg = syn_to_ratatui_color(style.foreground);
                        Span::styled(trimmed, Style::default().fg(fg))
                    })
                    .filter(|s| !s.content.is_empty())
                    .collect();
                lines.push(Line::from(spans));
            }
            Err(_) => {
                // Fallback: plain yellow
                let trimmed = line_str.trim_end_matches('\n').to_string();
                lines.push(Line::from(Span::styled(
                    trimmed,
                    Style::default().fg(Color::Yellow),
                )));
            }
        }
    }

    lines
}
