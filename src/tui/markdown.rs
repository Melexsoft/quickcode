use pulldown_cmark::{Event, Options, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// Convert a markdown string to ratatui Lines with styling.
/// Handles: headings, bold, italic, code spans, code blocks, lists, line breaks.
pub fn markdown_to_lines(input: &str) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut style_stack: Vec<Style> = vec![Style::default().fg(Color::LightGreen)];
    let mut in_code_block = false;
    let mut code_buffer = String::new();
    let mut code_block_lang = String::new();

    let parser = pulldown_cmark::Parser::new_ext(input, Options::all());
    for event in parser {
        match event {
            Event::Start(Tag::Heading { .. }) => {
                style_stack.push(
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                );
            }
            Event::End(TagEnd::Heading(_)) => {
                style_stack.pop();
                lines.push(Line::from(std::mem::take(&mut current)));
                lines.push(Line::from(Span::raw("")));
            }
            Event::Start(Tag::Strong) => {
                let base = style_stack.last().copied().unwrap_or_default();
                style_stack.push(base.add_modifier(Modifier::BOLD));
            }
            Event::End(TagEnd::Strong) => {
                style_stack.pop();
            }
            Event::Start(Tag::Emphasis) => {
                let base = style_stack.last().copied().unwrap_or_default();
                style_stack.push(base.add_modifier(Modifier::ITALIC));
            }
            Event::End(TagEnd::Emphasis) => {
                style_stack.pop();
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                in_code_block = true;
                if !current.is_empty() {
                    lines.push(Line::from(std::mem::take(&mut current)));
                }
                code_block_lang = match &kind {
                    pulldown_cmark::CodeBlockKind::Fenced(lang) => lang.to_string(),
                    pulldown_cmark::CodeBlockKind::Indented => String::new(),
                };
                // Push a placeholder style to keep the stack balanced for the matching pop
                style_stack.push(Style::default().fg(Color::Yellow));
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code_block = false;
                // Use syntect to highlight the buffered code
                let highlighted = crate::tui::highlight::highlight_code(&code_buffer, &code_block_lang);
                lines.extend(highlighted);
                lines.push(Line::from(Span::raw("")));
                code_buffer.clear();
                code_block_lang.clear();
                // Pop the placeholder style pushed in Start(CodeBlock)
                style_stack.pop();
            }
            Event::Code(text) => {
                // Inline code span
                current.push(Span::styled(
                    format!("`{}`", text),
                    Style::default().fg(Color::Yellow),
                ));
            }
            Event::Text(text) => {
                if in_code_block {
                    // Buffer code block text; syntect will highlight it at End(CodeBlock)
                    code_buffer.push_str(&text);
                } else {
                    let style = *style_stack.last().unwrap_or(&Style::default());
                    let text_str = text.to_string();
                    let mut first = true;
                    for line_str in text_str.split('\n') {
                        if !first {
                            lines.push(Line::from(std::mem::take(&mut current)));
                        }
                        first = false;
                        if !line_str.is_empty() {
                            current.push(Span::styled(line_str.to_string(), style));
                        }
                    }
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                lines.push(Line::from(std::mem::take(&mut current)));
            }
            Event::Start(Tag::List(_)) | Event::End(TagEnd::List(_)) => {}
            Event::Start(Tag::Item) => {
                current.push(Span::styled(
                    "  • ".to_string(),
                    Style::default().fg(Color::DarkGray),
                ));
            }
            Event::End(TagEnd::Item) => {
                lines.push(Line::from(std::mem::take(&mut current)));
            }
            Event::Start(Tag::Paragraph) => {}
            Event::End(TagEnd::Paragraph) => {
                if !current.is_empty() {
                    lines.push(Line::from(std::mem::take(&mut current)));
                }
                lines.push(Line::from(Span::raw("")));
            }
            Event::Rule => {
                lines.push(Line::from(Span::styled(
                    "─".repeat(40),
                    Style::default().fg(Color::DarkGray),
                )));
            }
            _ => {}
        }
    }

    if !current.is_empty() {
        lines.push(Line::from(current));
    }

    // Remove trailing blank lines
    while lines.last().map(|l: &Line| l.spans.is_empty() || l.spans.iter().all(|s| s.content.trim().is_empty())).unwrap_or(false) {
        lines.pop();
    }

    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_plain_text() {
        let lines = markdown_to_lines("Hello world");
        assert!(!lines.is_empty());
        let all_text: String = lines.iter()
            .flat_map(|l| l.spans.iter())
            .map(|s| s.content.as_ref())
            .collect();
        assert!(all_text.contains("Hello world"));
    }

    #[test]
    fn test_bold() {
        let lines = markdown_to_lines("**bold text**");
        assert!(!lines.is_empty());
    }

    #[test]
    fn test_code_block() {
        let lines = markdown_to_lines("```rust\nfn main() {}\n```");
        assert!(!lines.is_empty());
        // syntect produces Rgb colors; verify that some span content is present
        let all_text: String = lines.iter()
            .flat_map(|l| l.spans.iter())
            .map(|s| s.content.as_ref())
            .collect();
        assert!(all_text.contains("fn") || all_text.contains("main"));
    }

    #[test]
    fn test_empty_input() {
        let lines = markdown_to_lines("");
        assert!(lines.is_empty());
    }
}
