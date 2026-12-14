//! Exporting a chat to Markdown.
//!
//! Unlike HTML export (which delegates to Pi's `export_html` RPC command),
//! Markdown export is built locally from the `Conversation` model. This gives
//! us full control over the output format and works even when no child is
//! running.
//!
//! The rendering rules are kept here as plain functions so they can be unit
//! tested without a display server (AGENTS.md § Testing).

use crate::conversation::{Block, Conversation, Role, ToolCall, ToolStatus};

/// Render a conversation to Markdown.
///
/// The output is designed to be readable in any Markdown viewer (GitHub,
/// Obsidian, etc.) and to preserve the conversation structure clearly.
pub fn render(conversation: &Conversation, chat_title: &str) -> String {
    let mut out = String::new();

    // Title
    out.push_str("# ");
    out.push_str(chat_title);
    out.push_str("\n\n");

    // Turns
    for turn in conversation.turns() {
        render_turn(&mut out, turn);
    }

    out
}

fn render_turn(out: &mut String, turn: &crate::conversation::Turn) {
    match turn.role {
        Role::User => render_user_turn(out, turn),
        Role::Assistant => render_assistant_turn(out, turn),
        Role::System => render_system_turn(out, turn),
    }
}

fn render_user_turn(out: &mut String, turn: &crate::conversation::Turn) {
    out.push_str("## 👤 User\n\n");

    for block in &turn.blocks {
        match block {
            Block::Text(text) => {
                out.push_str(text);
                out.push('\n');
            }
            Block::Image { mime_type, data } => {
                // For images, we can't embed them in a portable way in Markdown
                // without a URL, so we note their presence.
                out.push_str(&format!(
                    "*[Image: {} ({} bytes base64)]*\n",
                    mime_type,
                    data.len()
                ));
            }
            _ => {}
        }
    }

    out.push('\n');
}

fn render_assistant_turn(out: &mut String, turn: &crate::conversation::Turn) {
    out.push_str("## 🤖 Assistant\n\n");

    // Collect blocks by type for ordered rendering
    let mut text_blocks = Vec::new();
    let mut thinking_blocks = Vec::new();
    let mut tool_calls = Vec::new();

    for block in &turn.blocks {
        match block {
            Block::Text(text) => text_blocks.push(text.clone()),
            Block::Thinking(text) => thinking_blocks.push(text.clone()),
            Block::ToolCall(tc) => tool_calls.push(tc.clone()),
            Block::Image { mime_type, data } => {
                text_blocks.push(format!(
                    "*[Image: {} ({} bytes base64)]*",
                    mime_type,
                    data.len()
                ));
            }
            Block::FileChanges(files) => {
                let mut file_list = String::from("**Files changed:**\n");
                for file in files {
                    file_list.push_str(&format!("- `{}` ({})\n", file.path, file.kind));
                }
                text_blocks.push(file_list);
            }
        }
    }

    // Render thinking blocks first if any
    if !thinking_blocks.is_empty() {
        out.push_str("<details>\n<summary>💭 Thinking</summary>\n\n");
        for thinking in &thinking_blocks {
            out.push_str(thinking);
            out.push('\n');
        }
        out.push_str("\n</details>\n\n");
    }

    // Render text content
    for text in &text_blocks {
        out.push_str(text);
        out.push('\n');
    }

    // Render tool calls
    for tc in &tool_calls {
        render_tool_call(out, tc);
    }

    // Render error if present
    if let Some(error) = &turn.error {
        out.push_str(&format!("\n**⚠️ Error:** {}\n", error));
    }

    // Render truncation notice
    if turn.truncated {
        out.push_str("\n*⚠️ Response was truncated (hit token limit)*\n");
    }

    out.push('\n');
}

fn render_system_turn(out: &mut String, turn: &crate::conversation::Turn) {
    out.push_str("## ⚙️ System\n\n");

    for block in &turn.blocks {
        match block {
            Block::Text(text) => {
                out.push_str(text);
                out.push('\n');
            }
            Block::FileChanges(files) => {
                out.push_str("**Files changed:**\n");
                for file in files {
                    out.push_str(&format!("- `{}` ({})\n", file.path, file.kind));
                }
            }
            Block::ToolCall(tc) => {
                render_tool_call(out, tc);
            }
            _ => {}
        }
    }

    out.push('\n');
}

fn render_tool_call(out: &mut String, tc: &ToolCall) {
    let status_icon = match tc.status {
        ToolStatus::Pending => "⏳",
        ToolStatus::Running => "🔄",
        ToolStatus::Ok => "✅",
        ToolStatus::Error => "❌",
    };

    out.push_str(&format!("### {} Tool: `{}`\n\n", status_icon, tc.name));

    // Arguments
    if !tc.arguments.is_empty() {
        out.push_str("**Arguments:**\n");
        out.push_str(&format!("```json\n{}\n```\n\n", tc.arguments));
    }

    // Output
    if let Some(output) = &tc.output {
        out.push_str("**Output:**\n");
        out.push_str(&format!("```\n{}\n```\n\n", output));
    }

    // Duration
    if let Some(duration) = tc.duration_ms {
        out.push_str(&format!("*Duration: {}ms*\n\n", duration));
    }
}

/// A filename to offer in the save dialog for Markdown export.
pub fn suggested_filename(chat_title: &str) -> String {
    let cleaned: String = chat_title
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => '-',
            c => c,
        })
        .collect();

    let trimmed = cleaned.trim().trim_matches(['-', '.']).trim();
    let base = if trimmed.is_empty() { "chat" } else { trimmed };

    let base: String = base.chars().take(80).collect();
    format!("{}.md", base.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{Block, ChangedFile, Conversation, Role, ToolCall, ToolStatus, Turn};

    #[test]
    fn renders_simple_user_turn() {
        let mut turn = Turn::new(Role::User);
        turn.blocks.push(Block::Text("Hello, world!".to_string()));

        let mut output = String::new();
        render_user_turn(&mut output, &turn);
        assert!(output.contains("## 👤 User"));
        assert!(output.contains("Hello, world!"));
    }

    #[test]
    fn renders_assistant_with_thinking() {
        let mut turn = Turn::new(Role::Assistant);
        turn.blocks
            .push(Block::Thinking("Let me think...".to_string()));
        turn.blocks
            .push(Block::Text("Here's the answer.".to_string()));

        let mut output = String::new();
        render_assistant_turn(&mut output, &turn);

        assert!(output.contains("## 🤖 Assistant"));
        assert!(output.contains("<details>"));
        assert!(output.contains("Let me think..."));
        assert!(output.contains("Here's the answer."));
    }

    #[test]
    fn renders_tool_calls() {
        let mut turn = Turn::new(Role::Assistant);
        turn.blocks.push(Block::ToolCall(ToolCall {
            id: "test-1".to_string(),
            name: "bash".to_string(),
            arguments: r#"{"command": "ls -la"}"#.to_string(),
            status: ToolStatus::Ok,
            output: Some("total 0\ndrwxr-xr-x  2 user user 40 Jan  1 00:00 .".to_string()),
            duration_ms: Some(150),
            progress: None,
        }));

        let mut output = String::new();
        render_assistant_turn(&mut output, &turn);

        assert!(output.contains("### ✅ Tool: `bash`"));
        assert!(output.contains("```json"));
        assert!(output.contains("ls -la"));
        assert!(output.contains("```"));
        assert!(output.contains("total 0"));
        assert!(output.contains("*Duration: 150ms*"));
    }

    #[test]
    fn renders_file_changes() {
        let mut turn = Turn::new(Role::System);
        turn.blocks.push(Block::FileChanges(vec![
            ChangedFile {
                path: "src/main.rs".to_string(),
                kind: "modified".to_string(),
            },
            ChangedFile {
                path: "README.md".to_string(),
                kind: "added".to_string(),
            },
        ]));

        let mut output = String::new();
        render_system_turn(&mut output, &turn);

        assert!(output.contains("## ⚙️ System"));
        assert!(output.contains("**Files changed:**"));
        assert!(output.contains("`src/main.rs` (modified)"));
        assert!(output.contains("`README.md` (added)"));
    }

    #[test]
    fn renders_errors() {
        let mut turn = Turn::new(Role::Assistant);
        turn.blocks
            .push(Block::Text("Partial response".to_string()));
        turn.error = Some("Connection timeout".to_string());

        let mut output = String::new();
        render_assistant_turn(&mut output, &turn);

        assert!(output.contains("**⚠️ Error:** Connection timeout"));
    }

    #[test]
    fn renders_truncation_notice() {
        let mut turn = Turn::new(Role::Assistant);
        turn.blocks.push(Block::Text("This is a long".to_string()));
        turn.truncated = true;

        let mut output = String::new();
        render_assistant_turn(&mut output, &turn);

        assert!(output.contains("*⚠️ Response was truncated"));
    }

    #[test]
    fn suggested_filename_sanitizes() {
        assert_eq!(suggested_filename("Test Chat"), "Test Chat.md");
        assert_eq!(suggested_filename("Test/Chat"), "Test-Chat.md");
        assert_eq!(suggested_filename(""), "chat.md");
        assert_eq!(suggested_filename("..."), "chat.md");
    }

    #[test]
    fn suggested_filename_truncates_long_names() {
        let long_name = "a".repeat(100);
        let result = suggested_filename(&long_name);
        assert!(result.len() <= 83); // 80 chars + ".md"
        assert!(result.ends_with(".md"));
    }

    #[test]
    fn renders_image_placeholder() {
        let mut turn = Turn::new(Role::User);
        turn.blocks.push(Block::Image {
            mime_type: "image/png".to_string(),
            data: "iVBORw0KGgoAAAANSUhEUg==".to_string(),
        });

        let mut output = String::new();
        render_user_turn(&mut output, &turn);

        assert!(
            output.contains("*[Image: image/png"),
            "output was: {output}"
        );
        assert!(output.contains("bytes base64)]*"), "output was: {output}");
    }

    #[test]
    fn renders_full_conversation() {
        let mut conv = Conversation::new();

        // Add a user message
        conv.push_local_user("What is 2+2?".to_string());

        // Add an assistant response
        let mut assistant_turn = Turn::new(Role::Assistant);
        assistant_turn
            .blocks
            .push(Block::Text("2+2 equals 4.".to_string()));
        // We can't directly push to conv.turns, so let's test render() with a constructed conversation

        // For integration testing, we'll use the load method
        let messages: Vec<pi_client::rpc::Message> = vec![
            serde_json::from_value(serde_json::json!({
                "role": "user",
                "content": "What is 2+2?",
                "timestamp": 1
            }))
            .unwrap(),
            serde_json::from_value(serde_json::json!({
                "role": "assistant",
                "content": [{"type": "text", "text": "2+2 equals 4."}],
                "stopReason": "stop",
                "timestamp": 2
            }))
            .unwrap(),
        ];

        let mut conv2 = Conversation::new();
        conv2.load(messages);

        let output = render(&conv2, "Math Question");

        assert!(output.contains("# Math Question"));
        assert!(output.contains("## 👤 User"));
        assert!(output.contains("What is 2+2?"));
        assert!(output.contains("## 🤖 Assistant"));
        assert!(output.contains("2+2 equals 4."));
    }
}
