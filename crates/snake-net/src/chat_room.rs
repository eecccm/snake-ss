//! 房间聊天投递、等待大厅 40 条内存环形缓冲与掉线重连补发（纯离线，无网络 IO）。
//!
//! 对应方案 §10.2（`chat_msg` / `lobby_chat_msg` / `lobby_chat_recent`）与 v4.8 Q6 B / v5.8 Q4 A：
//! - 局内玩家频道：投递给所有在线玩家（含房主）**以及所有在线观众**；
//! - 局内观众频道：只投递给在线观众，玩家/房主收不到；
//! - 局内消息返回 `record_in_match_chat=true`，由调用方写入主机录像事件流（本模块不落盘）；
//! - 等待大厅频道：所有在线在房成员可见；主机内存环形缓冲最多保留最近 40 条，进对局期间停用但
//!   不清空，回等待大厅仍可补发；**绝不写入录像/磁盘**；
//! - `lobby_chat_recent` 只在等待大厅阶段、同一设备同一身份且因网络掉线重连成功时返回；
//!   新成员、主动退出/判负保留席位后回归（`JoinGrant.network_reconnect=false`）、被踢后重入不补发；
//! - `allow_chat=false` 或 `lobby_channel=false` 时不产生、不缓存、不补发大厅消息。
//!
//! 边界：本模块只生成消息体与收件人列表，不负责实际网络发送、加密、去重表迁移（转职由
//! [`ChatRoom::on_switch_role`] 委托 [`crate::chat::ChatHub`]）与录像写入。

use crate::chat::{ChatAck, ChatChannel, ChatConfig, ChatError, ChatHub, ChatSender, ChatSubmit};
use crate::lobby::{Lobby, PlayerKind, RoomPhase};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// 等待大厅频道在主机内存中保留的最近消息条数。
pub const LOBBY_CHAT_HISTORY_MAX: usize = 40;

/// `chat_msg` / `lobby_chat_msg` 的发送者角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatFromRole {
    Host,
    Player,
    Spectator,
}

/// 局内 `chat_msg`：玩家频道全员（含观众）可见，观众频道仅观众可见。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMsg {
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

/// 等待大厅频道 `lobby_chat_msg`：所有在房成员可见，不写录像。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LobbyChatMsg {
    pub msg_id: u64,
    pub msg_seq: u64,
    pub client_msg_id: String,
    pub from_role: ChatFromRole,
    pub from_id: u32,
    pub name: String,
    pub text: String,
    pub ts: u64,
}

/// 重连补发 `lobby_chat_recent`：`msgs` 按时间升序，最多 40 条；`truncated` 表示缓冲已丢弃更早消息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LobbyChatRecent {
    pub msgs: Vec<LobbyChatMsg>,
    pub truncated: bool,
}

/// 一次成功聊天需要投递的内容与收件人（`ChatSender` 用作连接/身份键；实际发送由连接层按此映射）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatDelivery {
    InGame {
        message: ChatMsg,
        recipients: Vec<ChatSender>,
        /// 局内消息需由调用方写入单局录像事件流 `chat[]`；等待大厅消息恒为 `false`。
        record_in_match_chat: bool,
    },
    Lobby {
        message: LobbyChatMsg,
        recipients: Vec<ChatSender>,
        record_in_match_chat: bool,
    },
}

impl ChatDelivery {
    pub fn recipients(&self) -> &[ChatSender] {
        match self {
            ChatDelivery::InGame { recipients, .. } | ChatDelivery::Lobby { recipients, .. } => {
                recipients
            }
        }
    }

    pub fn record_in_match_chat(&self) -> bool {
        match self {
            ChatDelivery::InGame {
                record_in_match_chat,
                ..
            }
            | ChatDelivery::Lobby {
                record_in_match_chat,
                ..
            } => *record_in_match_chat,
        }
    }
}

/// `ChatRoom::submit` 的结果：`ack` 总是返回（重复请求 `duplicate=true`）；
/// 首次成功时 `delivery=Some(...)`，幂等重复请求 `delivery=None`（不得再次广播/入缓冲/写录像）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatDispatch {
    pub ack: ChatAck,
    pub delivery: Option<ChatDelivery>,
}

/// 房间聊天分发与等待大厅环形缓冲。
#[derive(Debug, Clone)]
pub struct ChatRoom {
    config: ChatConfig,
    hub: ChatHub,
    lobby_history: VecDeque<LobbyChatMsg>,
    lobby_msg_seq: u64,
    total_lobby_messages: u64,
}

impl ChatRoom {
    pub fn new(config: ChatConfig) -> Self {
        Self {
            config: config.clone(),
            hub: ChatHub::new(config),
            lobby_history: VecDeque::with_capacity(LOBBY_CHAT_HISTORY_MAX),
            lobby_msg_seq: 0,
            total_lobby_messages: 0,
        }
    }

    /// 按大厅创建时锁定的 `allow_chat` / `lobby_channel` 开关创建。
    pub fn for_lobby(lobby: &Lobby) -> Self {
        Self::new(ChatConfig {
            allow_chat: lobby.config.allow_chat,
            lobby_channel: lobby.config.lobby_channel,
        })
    }

    pub fn hub(&self) -> &ChatHub {
        &self.hub
    }

    pub fn hub_mut(&mut self) -> &mut ChatHub {
        &mut self.hub
    }

    /// 当前大厅频道环形缓冲（按时间升序，最多 40 条）。
    pub fn lobby_history(&self) -> Vec<LobbyChatMsg> {
        self.lobby_history.iter().cloned().collect()
    }

    /// 本房间累计产生的大厅频道消息条数（用于计算 `truncated`）。
    pub fn total_lobby_messages(&self) -> u64 {
        self.total_lobby_messages
    }

    /// 处理一条聊天请求并生成投递计划。
    ///
    /// - `lobby` 用于确定房间阶段、成员昵称、在线收件人与阶段校验；
    /// - `member_key` 建议传 `device_id`（同设备玩家+观众共享限流）；
    /// - `frame` 仅用于局内 `chat_msg`（等待大厅消息按协议不带 `frame`）。
    #[allow(clippy::too_many_arguments)]
    pub fn submit(
        &mut self,
        lobby: &Lobby,
        sender: ChatSender,
        member_key: &str,
        channel: ChatChannel,
        raw_text: &str,
        client_msg_id: &str,
        now_ms: u64,
        frame: u32,
    ) -> Result<ChatDispatch, ChatError> {
        let (name, from_id, from_role) =
            resolve_online_sender(lobby, sender).ok_or(ChatError::Forbidden)?;
        let submit: ChatSubmit = self.hub.submit(
            sender,
            member_key,
            channel,
            lobby.phase,
            raw_text,
            client_msg_id,
            now_ms,
        )?;
        let ack = submit.ack;
        let Some(text) = submit.normalized_text else {
            // 幂等重复：只回原确认，不再次投递、不入缓冲、不写录像。
            return Ok(ChatDispatch {
                ack,
                delivery: None,
            });
        };
        let delivery = match channel {
            ChatChannel::Player | ChatChannel::Spectator => {
                let message = ChatMsg {
                    msg_id: ack.msg_id,
                    client_msg_id: ack.client_msg_id.clone(),
                    from_role,
                    from_id,
                    name,
                    channel,
                    text,
                    ts: ack.ts,
                    frame,
                };
                let recipients = recipients_for(lobby, channel);
                ChatDelivery::InGame {
                    message,
                    recipients,
                    record_in_match_chat: true,
                }
            }
            ChatChannel::Lobby => {
                self.lobby_msg_seq += 1;
                self.total_lobby_messages += 1;
                let message = LobbyChatMsg {
                    msg_id: ack.msg_id,
                    msg_seq: self.lobby_msg_seq,
                    client_msg_id: ack.client_msg_id.clone(),
                    from_role,
                    from_id,
                    name,
                    text,
                    ts: ack.ts,
                };
                self.push_lobby_history(message.clone());
                let recipients = recipients_for(lobby, ChatChannel::Lobby);
                ChatDelivery::Lobby {
                    message,
                    recipients,
                    record_in_match_chat: false,
                }
            }
        };
        Ok(ChatDispatch {
            ack,
            delivery: Some(delivery),
        })
    }

    fn push_lobby_history(&mut self, message: LobbyChatMsg) {
        if self.lobby_history.len() == LOBBY_CHAT_HISTORY_MAX {
            self.lobby_history.pop_front();
        }
        self.lobby_history.push_back(message);
    }

    /// 掉线重连大厅补发：仅当 `network_reconnect=true`（由 `JoinGrant.network_reconnect` 提供）、
    /// 当前处于等待大厅阶段、聊天与大厅频道均开启且缓冲非空时返回 `lobby_chat_recent`。
    /// 新加入、主动退出/判负保留席位后凭令牌回原席、被踢后重入均不补发。
    pub fn backfill_lobby_recent(
        &self,
        phase: RoomPhase,
        network_reconnect: bool,
    ) -> Option<LobbyChatRecent> {
        if !network_reconnect || phase != RoomPhase::Lobby {
            return None;
        }
        if !(self.config.allow_chat && self.config.lobby_channel) {
            return None;
        }
        if self.lobby_history.is_empty() {
            return None;
        }
        Some(LobbyChatRecent {
            msgs: self.lobby_history.iter().cloned().collect(),
            truncated: self.total_lobby_messages > self.lobby_history.len() as u64,
        })
    }

    /// 观众转玩家：迁移最近 24h 去重记录并清零连续计数、保留剩余冷却。
    pub fn on_switch_role(&mut self, member_key: &str, old_sid: u32, new_pid: u8, now_ms: u64) {
        self.hub
            .on_switch_role(member_key, old_sid, new_pid, now_ms);
    }

    pub fn prune_dedupe(&mut self, now_ms: u64) -> usize {
        self.hub.prune_dedupe(now_ms)
    }
}

fn resolve_online_sender(lobby: &Lobby, sender: ChatSender) -> Option<(String, u32, ChatFromRole)> {
    match sender {
        ChatSender::Host => lobby
            .players
            .iter()
            .find(|p| p.is_host && p.kind == PlayerKind::Human && p.online)
            .map(|p| (p.name.clone(), u32::from(p.pid), ChatFromRole::Host)),
        ChatSender::Player(pid) => lobby
            .players
            .iter()
            .find(|p| p.pid == pid && !p.is_host && p.kind == PlayerKind::Human && p.online)
            .map(|p| (p.name.clone(), u32::from(pid), ChatFromRole::Player)),
        ChatSender::Spectator(sid) => lobby
            .spectators
            .iter()
            .find(|s| s.sid == sid && s.online)
            .map(|s| (s.name.clone(), sid, ChatFromRole::Spectator)),
    }
}

/// 在线收件人：`Player` 频道 → 在线真人玩家（房主用 `Host` 表示）+ 全部在线观众；
/// `Spectator` 频道 → 仅在线观众；`Lobby` → 全部在线在房成员。
fn recipients_for(lobby: &Lobby, channel: ChatChannel) -> Vec<ChatSender> {
    let mut out = Vec::new();
    let include_players = matches!(channel, ChatChannel::Player | ChatChannel::Lobby);
    let include_spectators = matches!(
        channel,
        ChatChannel::Player | ChatChannel::Spectator | ChatChannel::Lobby
    );
    if include_players {
        for p in &lobby.players {
            if p.kind == PlayerKind::Human && p.online {
                out.push(if p.is_host {
                    ChatSender::Host
                } else {
                    ChatSender::Player(p.pid)
                });
            }
        }
    }
    if include_spectators {
        for s in &lobby.spectators {
            if s.online {
                out.push(ChatSender::Spectator(s.sid));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lobby::RoomConfig;

    fn lobby_with_members() -> Lobby {
        let mut lobby = Lobby::new(
            RoomConfig::default(),
            "room-chat",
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
    fn player_channel_reaches_players_host_and_spectators_while_spectator_channel_is_isolated() {
        let mut lobby = lobby_with_members();
        lobby.phase = RoomPhase::Playing;
        let mut room = ChatRoom::for_lobby(&lobby);

        // 房主发玩家频道：玩家、房主与观众都收到；文本规范化；带 frame。
        let dispatch = room
            .submit(
                &lobby,
                ChatSender::Host,
                "dev-host",
                ChatChannel::Player,
                "  加油\n冲 ",
                "c-host",
                0,
                7,
            )
            .unwrap();
        let delivery = dispatch.delivery.unwrap();
        match &delivery {
            ChatDelivery::InGame {
                message,
                recipients,
                record_in_match_chat,
            } => {
                assert_eq!(message.msg_id, dispatch.ack.msg_id);
                assert_eq!(message.client_msg_id, "c-host");
                assert_eq!(message.from_role, ChatFromRole::Host);
                assert_eq!(message.from_id, 1);
                assert_eq!(message.name, "房主");
                assert_eq!(message.channel, ChatChannel::Player);
                assert_eq!(message.text, "加油 冲");
                assert_eq!(message.ts, 0);
                assert_eq!(message.frame, 7);
                assert_eq!(
                    recipients,
                    &vec![
                        ChatSender::Host,
                        ChatSender::Player(2),
                        ChatSender::Spectator(1)
                    ]
                );
                assert!(record_in_match_chat);
            }
            ChatDelivery::Lobby { .. } => panic!("玩家频道不应生成大厅消息"),
        }
        assert!(!dispatch.ack.duplicate);

        // 同发送者 + client_msg_id 幂等重复：只回原确认，不再次投递。
        let dup = room
            .submit(
                &lobby,
                ChatSender::Host,
                "dev-host",
                ChatChannel::Player,
                "不同文本",
                "c-host",
                10,
                8,
            )
            .unwrap();
        assert!(dup.ack.duplicate);
        assert_eq!(dup.ack.msg_id, dispatch.ack.msg_id);
        assert!(dup.delivery.is_none());

        // 观众频道只发给在线观众，不发给玩家/房主。
        let spectator = room
            .submit(
                &lobby,
                ChatSender::Spectator(1),
                "dev-s1",
                ChatChannel::Spectator,
                "这个走位漂亮",
                "c-spec",
                0,
                9,
            )
            .unwrap();
        match spectator.delivery.unwrap() {
            ChatDelivery::InGame {
                message,
                recipients,
                record_in_match_chat,
            } => {
                assert_eq!(message.from_role, ChatFromRole::Spectator);
                assert_eq!(message.from_id, 1);
                assert_eq!(message.name, "观众甲");
                assert_eq!(message.channel, ChatChannel::Spectator);
                assert_eq!(recipients, vec![ChatSender::Spectator(1)]);
                assert!(record_in_match_chat);
            }
            ChatDelivery::Lobby { .. } => panic!("观众频道不应生成大厅消息"),
        }

        // 玩家频道消息：观众也可旁观；离线观众不列入收件人。
        lobby.spectators[0].online = false;
        let player = room
            .submit(
                &lobby,
                ChatSender::Player(2),
                "dev-p2",
                ChatChannel::Player,
                "我先走了",
                "c-p2",
                0,
                10,
            )
            .unwrap();
        match player.delivery.unwrap() {
            ChatDelivery::InGame {
                message,
                recipients,
                ..
            } => {
                assert_eq!(message.from_role, ChatFromRole::Player);
                assert_eq!(message.from_id, 2);
                assert_eq!(message.name, "玩家二");
                assert_eq!(recipients, vec![ChatSender::Host, ChatSender::Player(2)]);
            }
            ChatDelivery::Lobby { .. } => panic!("玩家频道不应生成大厅消息"),
        }
    }

    #[test]
    fn lobby_ring_buffer_keeps_last_40_and_backfills_only_for_network_reconnect_in_lobby() {
        let mut lobby = lobby_with_members();
        let mut room = ChatRoom::for_lobby(&lobby);

        for i in 1..=45u64 {
            let dispatch = room
                .submit(
                    &lobby,
                    ChatSender::Host,
                    "dev-host",
                    ChatChannel::Lobby,
                    &format!("msg-{i}"),
                    &format!("lobby-{i}"),
                    i * 4000,
                    i as u32,
                )
                .unwrap();
            let delivery = dispatch.delivery.unwrap();
            match delivery {
                ChatDelivery::Lobby {
                    message,
                    recipients,
                    record_in_match_chat,
                } => {
                    assert_eq!(message.msg_id, dispatch.ack.msg_id);
                    assert_eq!(message.msg_seq, i);
                    assert_eq!(message.client_msg_id, format!("lobby-{i}"));
                    assert_eq!(message.from_role, ChatFromRole::Host);
                    assert_eq!(message.from_id, 1);
                    assert_eq!(message.name, "房主");
                    assert_eq!(message.text, format!("msg-{i}"));
                    assert_eq!(message.ts, i * 4000);
                    assert_eq!(
                        recipients,
                        vec![
                            ChatSender::Host,
                            ChatSender::Player(2),
                            ChatSender::Spectator(1)
                        ]
                    );
                    assert!(!record_in_match_chat);
                }
                ChatDelivery::InGame { .. } => panic!("大厅频道不应生成局内聊天"),
            }
        }
        let history = room.lobby_history();
        assert_eq!(history.len(), LOBBY_CHAT_HISTORY_MAX);
        assert_eq!(history.first().unwrap().msg_seq, 6);
        assert_eq!(history.first().unwrap().text, "msg-6");
        assert_eq!(history.last().unwrap().msg_seq, 45);
        assert_eq!(room.total_lobby_messages(), 45);

        // 只有等待大厅阶段 + 网络掉线重连才补发，且 truncated=true。
        let recent = room
            .backfill_lobby_recent(RoomPhase::Lobby, true)
            .expect("应补发大厅最近 40 条");
        assert_eq!(recent.msgs.len(), 40);
        assert_eq!(recent.msgs[0].msg_seq, 6);
        assert_eq!(recent.msgs[39].msg_seq, 45);
        assert!(recent.truncated);
        assert!(
            room.backfill_lobby_recent(RoomPhase::Lobby, false)
                .is_none()
        );
        assert!(
            room.backfill_lobby_recent(RoomPhase::Playing, true)
                .is_none()
        );

        // 进入对局后大厅频道停用但缓冲保留；回等待大厅后重连仍可补发。
        lobby.phase = RoomPhase::Playing;
        assert_eq!(
            room.submit(
                &lobby,
                ChatSender::Host,
                "dev-host",
                ChatChannel::Lobby,
                "对局中发大厅",
                "lobby-x",
                200_000,
                50
            ),
            Err(ChatError::NotInLobby)
        );
        assert_eq!(room.lobby_history().len(), 40);
        lobby.phase = RoomPhase::Lobby;
        let again = room
            .backfill_lobby_recent(RoomPhase::Lobby, true)
            .expect("回到等待大厅后仍可补发");
        assert_eq!(again.msgs.len(), 40);
    }

    #[test]
    fn disabled_lobby_channel_produces_no_buffer_or_backfill() {
        let mut no_lobby_cfg = RoomConfig::default();
        no_lobby_cfg.lobby_channel = false;
        let mut lobby =
            Lobby::new(no_lobby_cfg, "room-chat", "房主", Some("dev-host".into())).unwrap();
        let mut room = ChatRoom::for_lobby(&lobby);
        assert_eq!(
            room.submit(
                &lobby,
                ChatSender::Host,
                "dev-host",
                ChatChannel::Lobby,
                "hi",
                "l1",
                0,
                0
            ),
            Err(ChatError::LobbyChannelDisabled)
        );
        assert!(room.lobby_history().is_empty());
        assert!(room.backfill_lobby_recent(RoomPhase::Lobby, true).is_none());
        // 仅大厅频道关闭不影响局内玩家频道。
        lobby.phase = RoomPhase::Playing;
        assert!(
            room.submit(
                &lobby,
                ChatSender::Host,
                "dev-host",
                ChatChannel::Player,
                "局内可用",
                "p1",
                0,
                1
            )
            .is_ok()
        );

        // allow_chat=false 全部只读且不缓冲不补发。
        let mut no_chat_cfg = RoomConfig::default();
        no_chat_cfg.allow_chat = false;
        let mut disabled_lobby =
            Lobby::new(no_chat_cfg, "room-chat-2", "房主", Some("dev-host".into())).unwrap();
        let mut disabled = ChatRoom::for_lobby(&disabled_lobby);
        assert_eq!(
            disabled.submit(
                &disabled_lobby,
                ChatSender::Host,
                "dev-host",
                ChatChannel::Lobby,
                "hi",
                "l2",
                0,
                0
            ),
            Err(ChatError::ChatDisabled)
        );
        assert!(disabled.lobby_history().is_empty());
        assert!(
            disabled
                .backfill_lobby_recent(RoomPhase::Lobby, true)
                .is_none()
        );
        disabled_lobby.phase = RoomPhase::Playing;
        assert_eq!(
            disabled.submit(
                &disabled_lobby,
                ChatSender::Host,
                "dev-host",
                ChatChannel::Player,
                "hi",
                "p2",
                0,
                1
            ),
            Err(ChatError::ChatDisabled)
        );
    }
}
