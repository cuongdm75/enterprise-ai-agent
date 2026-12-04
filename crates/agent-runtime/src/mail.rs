use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MailMessage {
    #[serde(default = "default_msg_id")]
    pub id: String,
    pub from: String,
    pub subject: String,
    pub body: String,
    #[serde(default)]
    pub received_at: Option<String>,
    #[serde(default)]
    pub attachments: Vec<String>,
}

fn default_msg_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub fn parse_inbox_messages(raw_text: &str) -> Result<Vec<MailMessage>> {
    let val: Value =
        serde_json::from_str(raw_text).context("failed to parse mail__read_inbox JSON")?;
    let msgs_val = val
        .get("messages")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let msgs: Vec<MailMessage> = serde_json::from_value(msgs_val)?;
    Ok(msgs)
}

pub fn format_mail_prompt(msg: &MailMessage) -> String {
    let received = msg.received_at.as_deref().unwrap_or("Không rõ");
    let attachments = if msg.attachments.is_empty() {
        "Không có".to_string()
    } else {
        msg.attachments.join(", ")
    };
    format!(
        "Phân loại email mới đến, tra cứu Ma trận phân công & Quy trình xử lý email, tạo thẻ giao việc trên Control Board và soạn bản nháp phản hồi (sau đó đề xuất gửi email để quản lý duyệt):\n\n\
         ID: {}\nFrom: {}\nSubject: {}\nReceived: {}\nAttachments: {}\nBody:\n{}",
        msg.id, msg.from, msg.subject, received, attachments, msg.body
    )
}
