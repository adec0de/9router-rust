//! RTK Token Saver: kompresi isi tool-result sebelum dikirim ke upstream.
//! Legacy mengklaim hemat 20–40% token dengan kompresi output tool (git diff, grep, ls…).
//! Implementasi Rust ini melakukan kompresi nyata & terukur:
//! - potong hasil tool yang sangat panjang (sisakan head + tail, tandai eksplisit),
//! - hilangkan baris duplikat berurutan dan kode ANSI,
//! - catat statistik ke `compressionAnalytics` (dipanggil gateway).
//!
//! Estimasi token memakai heuristik ~4 karakter/token bila provider tidak melaporkan usage nyata.

/// Hasil satu pase kompresi pada sebuah payload chat (OpenAI format).
#[derive(Debug, Default, Clone)]
pub struct CompressionReport {
    pub original_chars: usize,
    pub compressed_chars: usize,
    pub messages_changed: usize,
    pub skipped_reason: String,
}

impl CompressionReport {
    pub fn tokens_saved_est(&self) -> i64 {
        ((self.original_chars.saturating_sub(self.compressed_chars)) / 4) as i64
    }
}

/// Estimasi token kasar dari teks (≈4 char/token, minimum 1 untuk teks non-kosong).
pub fn estimate_tokens(text: &str) -> i64 {
    if text.is_empty() {
        0
    } else {
        ((text.chars().count() as i64) / 4).max(1)
    }
}

const ANSI_RE: &str = "\x1b\\[[0-9;]*[A-Za-z]";

/// Bersihkan satu blok teks tool: strip ANSI, dedupe baris berurutan, potong head/tail bila > batas.
pub fn compress_text(input: &str, max_chars: usize) -> String {
    let ansi = regex::Regex::new(ANSI_RE).expect("static regex");
    let cleaned = ansi.replace_all(input, "");
    let mut lines: Vec<&str> = Vec::new();
    let mut prev: Option<&str> = None;
    for line in cleaned.lines() {
        if Some(line) == prev && !line.trim().is_empty() {
            continue; // baris duplikat berurutan persis dibuang
        }
        prev = Some(line);
        lines.push(line);
    }
    let joined = lines.join("\n");
    if joined.len() <= max_chars || max_chars < 200 {
        return joined;
    }
    let head_len = max_chars * 3 / 5;
    let tail_len = max_chars - head_len;
    let head: String = joined.chars().take(head_len).collect();
    let tail: String = joined
        .chars()
        .rev()
        .take(tail_len)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    let dropped_est = (joined.len() - max_chars) / 4;
    format!("{head}\n…[RTK: ±{dropped_est} tokens terpotong]\n{tail}")
}

/// Kompresi payload OpenAI chat: hanya content pesan `tool` dan blok `tool_result` di dalam content array.
/// Mode: "off" tidak menyentuh apa pun; mode lain memakai batas per blok.
pub fn compress_chat_payload(
    payload: &mut serde_json::Value,
    mode: &str,
    max_chars: usize,
) -> CompressionReport {
    let mut report = CompressionReport::default();
    if mode.eq_ignore_ascii_case("off") {
        report.skipped_reason = "token saver off".into();
        return report;
    }
    let Some(messages) = payload.get_mut("messages").and_then(|v| v.as_array_mut()) else {
        report.skipped_reason = "no messages array".into();
        return report;
    };
    for msg in messages.iter_mut() {
        let role = msg
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        match msg.get_mut("content") {
            Some(serde_json::Value::String(text)) if role == "tool" => {
                report.original_chars += text.len();
                let after = compress_text(text, max_chars);
                report.compressed_chars += after.len();
                if after != *text {
                    *text = after;
                    report.messages_changed += 1;
                }
            }
            Some(serde_json::Value::Array(blocks)) => {
                for block in blocks.iter_mut() {
                    let btype = block
                        .get("type")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    if btype == "tool_result" {
                        if let Some(serde_json::Value::String(text)) = block.get_mut("content") {
                            report.original_chars += text.len();
                            let after = compress_text(text, max_chars);
                            report.compressed_chars += after.len();
                            if after != *text {
                                *text = after;
                                report.messages_changed += 1;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compresses_long_tool_output() {
        let long = "x".repeat(10_000);
        let out = compress_text(&long, 1000);
        assert!(out.len() < 1200);
        assert!(out.contains("RTK:"));
    }

    #[test]
    fn short_text_unchanged_but_ansi_stripped() {
        assert_eq!(compress_text("\x1b[31mred\x1b[0m", 5000), "red");
    }

    #[test]
    fn payload_tool_message_compressed() {
        let mut p = serde_json::json!({"messages":[
            {"role":"user","content":"hi"},
            {"role":"tool","content": "y".repeat(8000)}
        ]});
        let r = compress_chat_payload(&mut p, "balanced", 1000);
        assert_eq!(r.messages_changed, 1);
        assert!(r.tokens_saved_est() > 1000);
    }
}
