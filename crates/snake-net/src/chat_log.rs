//! 单局聊天录像归档、结算后 `chat_log_full` 与 `chat_sha256`（纯离线，确定性跨端哈希）。
//!
//! 对应方案 §10.2 / §12 / §20 与 v6.0 Q8 A、v6.1 Q7–Q8、v6.4 Q14 A：
//! - 只收录局内聊天（玩家频道与观众频道），等待大厅消息**绝不进入** `chat[]`、`chat_log_full` 或
//!   `chat_sha256`；
//! - 幂等重复请求（`ChatDispatch.delivery == None`）与相同 `msg_id` 重复记录不会二次入账；
//! - 每条记录只含 `msg_id/client_msg_id/from_role/from_id/name/channel/text/ts/frame`，不含
//!   `device_id` 与双公钥（v6.4 Q14 A）；
//! - `chat_sha256` 使用与平台/JSON 键序无关的确定性二进制编码（见 [`MatchChatLog::chat_sha256`]）：
//!   `SHA-256("snake-chat-log/1" || u64be(条数) || 每条固定大端字段与 u32be 长度前缀 UTF-8 字符串)`，
//!   输出 64 位小写 hex；结算后主机通过 `chat_log_full` 下发全部消息，各端可用
//!   [`ChatLogFull::chat_sha256`] 重算并与录像 `chat_sha256` 比对。
//!
//! 边界：本模块不写文件、不做传输/加密，也不负责录像库落盘与 `chat[]` 外层记录 schema。

use crate::chat::ChatChannel;
use crate::chat_room::{ChatDelivery, ChatDispatch, ChatFromRole, ChatMsg};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const CHAT_LOG_DOMAIN: &[u8] = b"snake-chat-log/1";

/// 单局录像 `chat[]` / `chat_log_full.messages[]` 元素。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatLogEntry {
    pub msg_id: u64,
    pub client_msg_id: String,
    pub from_role: ChatFromRole,
    pub from_id: u32,
    pub name: String,
    pub channel: ChatChannel,
    pub text: String,
    pub ts: u64,
    pub frame: u32,
}

impl From<&ChatMsg> for ChatLogEntry {
    fn from(msg: &ChatMsg) -> Self {
        Self {
            msg_id: msg.msg_id,
            client_msg_id: msg.client_msg_id.clone(),
            from_role: msg.from_role,
            from_id: msg.from_id,
            name: msg.name.clone(),
            channel: msg.channel,
            text: msg.text.clone(),
            ts: msg.ts,
            frame: msg.frame,
        }
    }
}

/// 结算后广播的 `chat_log_full`：含本局全部玩家与观众消息（不含大厅频道）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatLogFull {
    pub messages: Vec<ChatLogEntry>,
}

impl ChatLogFull {
    pub fn chat_sha256(&self) -> String {
        chat_log_sha256(&self.messages)
    }
}

/// 单局聊天日志（主机按成功局内投递逐条追加；每局开始时新建或 `clear`）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MatchChatLog {
    messages: Vec<ChatLogEntry>,
}

impl MatchChatLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn entries(&self) -> &[ChatLogEntry] {
        &self.messages
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// 开始新一局时清空（每局聊天隔离）。
    pub fn clear(&mut self) {
        self.messages.clear();
    }

    /// 直接追加一条局内消息；大厅频道或已存在的 `msg_id` 返回 `false` 且不入账。
    pub fn record_message(&mut self, msg: &ChatMsg) -> bool {
        if !matches!(msg.channel, ChatChannel::Player | ChatChannel::Spectator) {
            return false;
        }
        if self.messages.iter().any(|e| e.msg_id == msg.msg_id) {
            return false;
        }
        self.messages.push(ChatLogEntry::from(msg));
        true
    }

    /// 记录一次 `ChatRoom::submit` 结果：仅首次成功的局内投递入账。
    /// 返回 `true` 表示已写入；幂等重复（`delivery=None`）或大厅消息返回 `false`。
    pub fn record_dispatch(&mut self, dispatch: &ChatDispatch) -> bool {
        match dispatch.delivery.as_ref() {
            Some(ChatDelivery::InGame { message, .. }) => self.record_message(message),
            Some(ChatDelivery::Lobby { .. }) | None => false,
        }
    }

    /// 结算后下发的完整聊天记录（含观众消息与中途加入前历史，因为主机逐条收录了全部局内消息）。
    pub fn full_log(&self) -> ChatLogFull {
        ChatLogFull {
            messages: self.messages.clone(),
        }
    }

    /// 64 位小写 hex SHA-256：与平台/JSON 键序无关的确定性编码。
    ///
    /// 编码输入（全部大端）：
    /// `"snake-chat-log/1"`、`u64(条数)`，随后每条依次：
    /// `u64(msg_id)`、`u32(len)+client_msg_id UTF-8`、`u8(from_role: host=0,player=1,spectator=2)`、
    /// `u32(from_id)`、`u32(len)+name UTF-8`、`u8(channel: player=0,spectator=1,lobby=2)`、
    /// `u32(len)+text UTF-8`、`u64(ts)`、`u32(frame)`。
    pub fn chat_sha256(&self) -> String {
        chat_log_sha256(&self.messages)
    }
}

fn chat_log_sha256(messages: &[ChatLogEntry]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(CHAT_LOG_DOMAIN);
    hasher.update((messages.len() as u64).to_be_bytes());
    for m in messages {
        hasher.update(m.msg_id.to_be_bytes());
        hash_str(&mut hasher, &m.client_msg_id);
        hasher.update([from_role_code(m.from_role)]);
        hasher.update(m.from_id.to_be_bytes());
        hash_str(&mut hasher, &m.name);
        hasher.update([channel_code(m.channel)]);
        hash_str(&mut hasher, &m.text);
        hasher.update(m.ts.to_be_bytes());
        hasher.update(m.frame.to_be_bytes());
    }
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn hash_str(hasher: &mut Sha256, s: &str) {
    hasher.update((s.len() as u32).to_be_bytes());
    hasher.update(s.as_bytes());
}

fn from_role_code(role: ChatFromRole) -> u8 {
    match role {
        ChatFromRole::Host => 0,
        ChatFromRole::Player => 1,
        ChatFromRole::Spectator => 2,
    }
}

fn channel_code(channel: ChatChannel) -> u8 {
    match channel {
        ChatChannel::Player => 0,
        ChatChannel::Spectator => 1,
        ChatChannel::Lobby => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{ChatConfig, ChatSender};
    use crate::chat_room::ChatRoom;
    use crate::lobby::{Lobby, RoomConfig, RoomPhase};

    fn lobby_with_members() -> Lobby {
        let mut lobby = Lobby::new(
            RoomConfig::default(),
            "room-log",
            "房主",
            Some("dev-host".into()),
        )
        .unwrap();
        lobby
            .join_human("玩家二", Some("dev-p2".into()), 1)
            .unwrap();
        lobby
            .join_spectator("观众甲", Some("dev-s1".into()), 2)
            .unwrap();
        lobby
    }

    #[test]
    fn match_log_records_only_in_game_first_success_and_never_lobby() {
        let mut lobby = lobby_with_members();
        let mut room = ChatRoom::new(ChatConfig::default());
        let mut log = MatchChatLog::new();

        // 等待大厅消息：不入录像/日志。
        let lobby_dispatch = room
            .submit(
                &lobby,
                ChatSender::Host,
                "dev-host",
                ChatChannel::Lobby,
                "大厅消息",
                "lobby-1",
                0,
                0,
            )
            .unwrap();
        assert!(!log.record_dispatch(&lobby_dispatch));
        assert!(log.is_empty());

        lobby.phase = RoomPhase::Playing;
        let p1 = room
            .submit(
                &lobby,
                ChatSender::Host,
                "dev-host",
                ChatChannel::Player,
                "  加油\n冲 ",
                "c-h",
                100,
                5,
            )
            .unwrap();
        assert!(log.record_dispatch(&p1));
        let s1 = room
            .submit(
                &lobby,
                ChatSender::Spectator(1),
                "dev-s1",
                ChatChannel::Spectator,
                "精彩",
                "c-s",
                100,
                6,
            )
            .unwrap();
        assert!(log.record_dispatch(&s1));
        let p2 = room
            .submit(
                &lobby,
                ChatSender::Player(2),
                "dev-p2",
                ChatChannel::Player,
                "再来",
                "c-p2",
                100,
                7,
            )
            .unwrap();
        assert!(log.record_dispatch(&p2));

        // 幂等重复（delivery=None）不入账；同 msg_id 直接重复记录也不入账。
        let dup = room
            .submit(
                &lobby,
                ChatSender::Host,
                "dev-host",
                ChatChannel::Player,
                "改过的文本",
                "c-h",
                200,
                8,
            )
            .unwrap();
        assert!(dup.delivery.is_none());
        assert!(!log.record_dispatch(&dup));
        assert_eq!(log.len(), 3);
        assert!(!log.record_message(match &p1.delivery {
            Some(ChatDelivery::InGame { message, .. }) => message,
            _ => unreachable!(),
        }));

        let entries = log.entries();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].text, "加油 冲");
        assert_eq!(entries[0].from_role, ChatFromRole::Host);
        assert_eq!(entries[0].from_id, 1);
        assert_eq!(entries[0].channel, ChatChannel::Player);
        assert_eq!(entries[0].frame, 5);
        assert_eq!(entries[1].from_role, ChatFromRole::Spectator);
        assert_eq!(entries[1].from_id, 1);
        assert_eq!(entries[1].channel, ChatChannel::Spectator);
        assert_eq!(entries[2].from_role, ChatFromRole::Player);
        assert_eq!(entries[2].from_id, 2);
        assert_eq!(entries[2].text, "再来");

        let full = log.full_log();
        assert_eq!(full.messages, entries);
        assert_eq!(full.chat_sha256(), log.chat_sha256());
        assert_eq!(log.chat_sha256().len(), 64);
        assert!(log
            .entries()
            .iter()
            .all(|e| !e.client_msg_id.is_empty() && e.channel != ChatChannel::Lobby));

        // 每局清空聊天隔离。
        log.clear();
        assert!(log.is_empty());
        assert_ne!(ChatLogFull::default().chat_sha256(), full.chat_sha256());
    }

    #[test]
    fn chat_sha256_is_deterministic_and_sensitive_to_every_field() {
        let base = vec![
            ChatLogEntry {
                msg_id: 1,
                client_msg_id: "c-1".into(),
                from_role: ChatFromRole::Host,
                from_id: 1,
                name: "房主".into(),
                channel: ChatChannel::Player,
                text: "你好".into(),
                ts: 1000,
                frame: 5,
            },
            ChatLogEntry {
                msg_id: 2,
                client_msg_id: "c-2".into(),
                from_role: ChatFromRole::Spectator,
                from_id: 3,
                name: "观众".into(),
                channel: ChatChannel::Spectator,
                text: "漂亮".into(),
                ts: 1000,
                frame: 6,
            },
        ];
        let hash = chat_log_sha256(&base);
        assert_eq!(hash.len(), 64);
        assert!(hash
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_eq!(hash, chat_log_sha256(&base.clone()));

        // 参考向量（固定跨平台编码，修改任一字节/字段都会改变哈希）。
        assert_eq!(
            hash,
            "78138adce894187295a2aad489eb3d9c301ecc2c88c9bf03fd588861cd518d03"
        );

        // 字段敏感：文本、顺序、发送者、msg_id、frame 变化都会改变哈希。
        let mut changed = base.clone();
        changed[0].text = "你好！".into();
        assert_ne!(chat_log_sha256(&changed), hash);

        let mut reordered = base.clone();
        reordered.reverse();
        assert_ne!(chat_log_sha256(&reordered), hash);

        let mut changed_role = base.clone();
        changed_role[0].from_role = ChatFromRole::Player;
        assert_ne!(chat_log_sha256(&changed_role), hash);

        let mut changed_frame = base.clone();
        changed_frame[1].frame = 7;
        assert_ne!(chat_log_sha256(&changed_frame), hash);

        let mut changed_id = base.clone();
        changed_id[0].msg_id = 3;
        assert_ne!(chat_log_sha256(&changed_id), hash);

        let full = ChatLogFull { messages: base };
        assert_eq!(full.chat_sha256(), hash);
    }
}
