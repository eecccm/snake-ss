//! 聊天文本、限流与幂等去重（纯离线、时间注入，无网络 IO）。
//!
//! 对应方案 v6.0 Q8 / v6.1 Q7–Q8 / v6.3 Q14–Q17 / v6.4 Q15–Q16：
//! - 文本用 [`crate::rules::normalize_chat_text`] 规范化（空→`chat_empty`、>200 码点→`chat_too_long`）；
//! - 限流按成员键（建议 `device_id`，使同设备玩家/观众共享）维护：相邻成功消息间隔 >3 秒清零连续计数，
//!   连续短间隔累计到第 3 条时从该条发出时刻起算 3 秒限流期，期间每 0.5 秒最多 1 条，满 3 秒恢复 3 条额度；
//! - 仅成功广播的消息改变限流状态；被拒消息与幂等重复请求不消耗/不清零/不延长限流、不更新上次成功时间；
//! - 去重表按“发送者身份 + `client_msg_id`”在房间会话内幂等，重复只返回原确认 `duplicate=true`，
//!   不返回规范化文本（调用方据此不广播、不入录像/大厅缓冲）；默认保留最近 24 小时，超过容量软上限时
//!   LRU 淘汰最旧并累计告警计数（`evicted_forced`）；
//! - 观众转玩家可迁移最近 24 小时去重记录并清零连续计数、保留剩余冷却；掉线重连由同一成员键自然保留状态。
//!
//! 边界：本模块不负责频道可见性投递、大厅 40 条环形缓冲、录像写入、`lobby_chat_recent` 补发与传输层。

use crate::lobby::RoomPhase;
use crate::rules::{ChatTextError, normalize_chat_text};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const CHAT_BURST_MAX: u8 = 3;
pub const CHAT_IDLE_RESET_MS: u64 = 3_000;
pub const CHAT_THROTTLE_INTERVAL_MS: u64 = 500;
pub const CHAT_THROTTLE_LIFT_MS: u64 = 3_000;
/// 去重记录 24 小时软下限（毫秒）。
pub const CHAT_DEDUPE_RETENTION_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatChannel {
    Player,
    Spectator,
    Lobby,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatSender {
    Host,
    Player(u8),
    Spectator(u32),
}

impl ChatSender {
    /// 用于限流表/日志的稳定成员身份键；与 `client_msg_id` 组合为去重键。
    pub fn key(self) -> String {
        match self {
            ChatSender::Host => "host".to_owned(),
            ChatSender::Player(pid) => format!("player:{pid}"),
            ChatSender::Spectator(sid) => format!("spectator:{sid}"),
        }
    }
}

/// 限流状态机输出；`limit_state=throttled` 表示当前处于 3 秒限流期内（但本条可能因满足 0.5 秒间隔而放行）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatLimitState {
    Normal,
    Throttled,
}

/// `chat_ack` 消息体：成功消息的确认；重复请求返回首次确认并置 `duplicate=true`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatAck {
    pub channel: ChatChannel,
    pub client_msg_id: String,
    pub msg_id: u64,
    pub ts: u64,
    pub duplicate: bool,
}

/// `chat_throttled` 消息体：超限消息被拒绝时返回的等待时间与状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatThrottled {
    pub retry_after_ms: u64,
    pub limit_state: ChatLimitState,
    pub burst_count: u8,
    pub reset_after_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatPermit {
    pub limit_state: ChatLimitState,
    pub burst_count: u8,
    pub throttle_until_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ChatError {
    ChatDisabled,
    LobbyChannelDisabled,
    NotInLobby,
    NotSupported,
    Forbidden,
    ChatEmpty,
    ChatTooLong {
        max: usize,
    },
    ChatThrottled {
        retry_after_ms: u64,
        limit_state: ChatLimitState,
        burst_count: u8,
        reset_after_ms: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSubmit {
    pub ack: ChatAck,
    /// 首次成功时的规范化单行文本；幂等重复请求为 `None`（调用方不得再次广播/入缓冲/写入录像）。
    pub normalized_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatConfig {
    pub allow_chat: bool,
    pub lobby_channel: bool,
}

impl Default for ChatConfig {
    fn default() -> Self {
        Self {
            allow_chat: true,
            lobby_channel: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct MemberLimitState {
    burst_count: u8,
    last_success_ms: Option<u64>,
    throttle_until_ms: Option<u64>,
}

/// 按成员键（建议 `device_id`）共享的聊天限流器。
#[derive(Debug, Clone)]
pub struct ChatLimiter {
    members: HashMap<String, MemberLimitState>,
    burst_max: u8,
    idle_reset_ms: u64,
    throttle_interval_ms: u64,
    throttle_lift_ms: u64,
}

impl Default for ChatLimiter {
    fn default() -> Self {
        Self {
            members: HashMap::new(),
            burst_max: CHAT_BURST_MAX,
            idle_reset_ms: CHAT_IDLE_RESET_MS,
            throttle_interval_ms: CHAT_THROTTLE_INTERVAL_MS,
            throttle_lift_ms: CHAT_THROTTLE_LIFT_MS,
        }
    }
}

impl ChatLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// 查询某成员在当前时刻的剩余限流时间（不改变状态）。
    pub fn throttle_remaining_ms(&self, member_key: &str, now_ms: u64) -> Option<u64> {
        let st = self.members.get(member_key)?;
        let until = st.throttle_until_ms?;
        (now_ms < until).then(|| until - now_ms)
    }

    /// 尝试放行一条成功消息：放行则更新限流状态；被拒时状态完全不变（v6.1 Q7 A）。
    pub fn try_take(&mut self, member_key: &str, now_ms: u64) -> Result<ChatPermit, ChatThrottled> {
        let state = self.members.entry(member_key.to_owned()).or_default();

        // 满 3 秒自动解除限流并恢复连续 3 条额度。
        if let Some(until) = state.throttle_until_ms
            && now_ms >= until
        {
            state.throttle_until_ms = None;
            state.burst_count = 0;
            state.last_success_ms = None;
        }

        if let Some(until) = state.throttle_until_ms {
            // 限流期内每 0.5 秒最多 1 条；被拒时不更新 last_success_ms。
            let last = state.last_success_ms.unwrap_or(now_ms);
            let elapsed = now_ms.saturating_sub(last);
            if elapsed < self.throttle_interval_ms {
                return Err(ChatThrottled {
                    retry_after_ms: self.throttle_interval_ms - elapsed,
                    limit_state: ChatLimitState::Throttled,
                    burst_count: state.burst_count,
                    reset_after_ms: until.saturating_sub(now_ms),
                });
            }
            state.last_success_ms = Some(now_ms);
            return Ok(ChatPermit {
                limit_state: ChatLimitState::Throttled,
                burst_count: state.burst_count,
                throttle_until_ms: Some(until),
            });
        }

        // 未触发限流：与上一条成功消息间隔 >3 秒时连续计数清零（恰好 3 秒仍算连续短间隔）。
        if let Some(last) = state.last_success_ms
            && now_ms.saturating_sub(last) > self.idle_reset_ms
        {
            state.burst_count = 0;
        }
        state.burst_count = state.burst_count.saturating_add(1);
        state.last_success_ms = Some(now_ms);
        if state.burst_count >= self.burst_max {
            let until = now_ms.saturating_add(self.throttle_lift_ms);
            state.throttle_until_ms = Some(until);
            return Ok(ChatPermit {
                limit_state: ChatLimitState::Throttled,
                burst_count: state.burst_count,
                throttle_until_ms: Some(until),
            });
        }
        Ok(ChatPermit {
            limit_state: ChatLimitState::Normal,
            burst_count: state.burst_count,
            throttle_until_ms: None,
        })
    }

    /// 观众转玩家：继承剩余冷却时间，连续计数清零（v6.3 Q15 C）。
    /// 无冷却时同时清除上次成功时间，使下一条重新从第 1 条开始计数。
    pub fn on_switch_role(&mut self, member_key: &str) {
        let Some(state) = self.members.get_mut(member_key) else {
            return;
        };
        state.burst_count = 0;
        if state.throttle_until_ms.is_none() {
            state.last_success_ms = None;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DedupeEntry {
    ack: ChatAck,
    recorded_at_ms: u64,
    last_used_ms: u64,
    seq: u64,
}

/// 聊天幂等去重表：键为 `(ChatSender, client_msg_id)`；24h 为软下限，超容量时 LRU 淘汰并计数告警。
#[derive(Debug, Clone)]
pub struct ChatDedupe {
    entries: HashMap<(ChatSender, String), DedupeEntry>,
    retention_ms: u64,
    max_entries: Option<usize>,
    next_seq: u64,
    forced_evictions_total: u64,
    last_forced_evictions: u64,
}

impl Default for ChatDedupe {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            retention_ms: CHAT_DEDUPE_RETENTION_MS,
            max_entries: None,
            next_seq: 1,
            forced_evictions_total: 0,
            last_forced_evictions: 0,
        }
    }
}

impl ChatDedupe {
    pub fn with_capacity(max_entries: usize) -> Self {
        Self {
            max_entries: Some(max_entries),
            ..Self::default()
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 因超过软容量上限而被 LRU 强制淘汰（可能仍在 24h 内）的累计条数，对应本地告警
    /// `chat_dedupe_evicted(count)`。
    pub fn forced_evictions_total(&self) -> u64 {
        self.forced_evictions_total
    }

    pub fn last_forced_evictions(&self) -> u64 {
        self.last_forced_evictions
    }

    /// 查找成功消息记录；命中时返回首次确认的副本并置 `duplicate=true`（不刷新 24h 记录时间）。
    pub fn lookup(
        &mut self,
        sender: ChatSender,
        client_msg_id: &str,
        now_ms: u64,
    ) -> Option<ChatAck> {
        let entry = self.entries.get_mut(&(sender, client_msg_id.to_owned()))?;
        entry.last_used_ms = now_ms;
        let mut ack = entry.ack.clone();
        ack.duplicate = true;
        Some(ack)
    }

    /// 写入首次成功确认；若配置了容量上限则执行 `enforce_capacity`。
    pub fn insert(&mut self, sender: ChatSender, ack: ChatAck, now_ms: u64) {
        debug_assert!(!ack.duplicate);
        let key = (sender, ack.client_msg_id.clone());
        let seq = self.next_seq;
        self.next_seq += 1;
        self.entries.insert(
            key,
            DedupeEntry {
                ack,
                recorded_at_ms: now_ms,
                last_used_ms: now_ms,
                seq,
            },
        );
        self.enforce_capacity(now_ms);
    }

    /// 清理超过 24h 软下限的记录（常规回收，不计入强制淘汰告警）。
    pub fn prune_expired(&mut self, now_ms: u64) -> usize {
        let retention = self.retention_ms;
        let before = self.entries.len();
        self.entries
            .retain(|_, e| now_ms.saturating_sub(e.recorded_at_ms) <= retention);
        before - self.entries.len()
    }

    /// 先将超 24h 的记录回收；若仍超过容量上限，再按 LRU（`last_used_ms` 最小，同序取更早写入）
    /// 淘汰旧记录并累计强制淘汰告警计数。
    pub fn enforce_capacity(&mut self, now_ms: u64) -> u64 {
        let Some(max) = self.max_entries else {
            self.last_forced_evictions = 0;
            return 0;
        };
        if self.entries.len() <= max {
            self.last_forced_evictions = 0;
            return 0;
        }
        self.prune_expired(now_ms);
        let mut evicted = 0u64;
        while self.entries.len() > max {
            let Some(key) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| (e.last_used_ms, e.seq))
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.entries.remove(&key);
            evicted += 1;
        }
        self.forced_evictions_total += evicted;
        self.last_forced_evictions = evicted;
        evicted
    }

    /// 观众转玩家：把 `Spectator(old_sid)` 最近 24h 内的去重记录迁移到 `Player(new_pid)` 命名空间，
    /// 保留原确认（`msg_id/ts/channel` 不变）；重复 `client_msg_id` 以目标命名空间已有记录为准。
    pub fn migrate_spectator_to_player(&mut self, old_sid: u32, new_pid: u8, now_ms: u64) -> usize {
        let old_sender = ChatSender::Spectator(old_sid);
        let new_sender = ChatSender::Player(new_pid);
        let retention = self.retention_ms;
        let keys: Vec<(ChatSender, String)> = self
            .entries
            .iter()
            .filter(|((sender, _), e)| {
                *sender == old_sender && now_ms.saturating_sub(e.recorded_at_ms) <= retention
            })
            .map(|(k, _)| k.clone())
            .collect();
        let mut migrated = 0;
        for key in keys {
            let Some(entry) = self.entries.remove(&key) else {
                continue;
            };
            let target = (new_sender, key.1);
            if let std::collections::hash_map::Entry::Vacant(slot) = self.entries.entry(target) {
                slot.insert(entry);
                migrated += 1;
            }
        }
        migrated
    }
}

/// 聊天服务：组合开关/频道阶段校验、文本规范化、共享限流与幂等去重。
#[derive(Debug, Clone)]
pub struct ChatHub {
    config: ChatConfig,
    limiter: ChatLimiter,
    dedupe: ChatDedupe,
    next_msg_id: u64,
}

impl ChatHub {
    pub fn new(config: ChatConfig) -> Self {
        Self {
            config,
            limiter: ChatLimiter::new(),
            dedupe: ChatDedupe::default(),
            next_msg_id: 1,
        }
    }

    pub fn with_parts(config: ChatConfig, limiter: ChatLimiter, dedupe: ChatDedupe) -> Self {
        Self {
            config,
            limiter,
            dedupe,
            next_msg_id: 1,
        }
    }

    pub fn limiter(&self) -> &ChatLimiter {
        &self.limiter
    }

    pub fn dedupe(&self) -> &ChatDedupe {
        &self.dedupe
    }

    pub fn dedupe_mut(&mut self) -> &mut ChatDedupe {
        &mut self.dedupe
    }

    /// 处理一条聊天请求。
    ///
    /// `member_key` 建议使用 `device_id`（同设备玩家+观众共享限流）；`room_phase` 用于限制
    /// `lobby`/`lobby_chat` 与局内 `chat` 的阶段。
    #[allow(clippy::too_many_arguments)]
    pub fn submit(
        &mut self,
        sender: ChatSender,
        member_key: &str,
        channel: ChatChannel,
        room_phase: RoomPhase,
        raw_text: &str,
        client_msg_id: &str,
        now_ms: u64,
    ) -> Result<ChatSubmit, ChatError> {
        if !self.config.allow_chat {
            return Err(ChatError::ChatDisabled);
        }
        match channel {
            ChatChannel::Lobby => {
                if room_phase != RoomPhase::Lobby {
                    return Err(ChatError::NotInLobby);
                }
                if !self.config.lobby_channel {
                    return Err(ChatError::LobbyChannelDisabled);
                }
            }
            ChatChannel::Player | ChatChannel::Spectator => {
                if room_phase != RoomPhase::Playing {
                    return Err(ChatError::NotSupported);
                }
            }
        }
        let channel_allowed = matches!(
            (sender, channel),
            (
                ChatSender::Spectator(_),
                ChatChannel::Spectator | ChatChannel::Lobby
            ) | (
                ChatSender::Host | ChatSender::Player(_),
                ChatChannel::Player | ChatChannel::Lobby
            )
        );
        if !channel_allowed {
            return Err(ChatError::Forbidden);
        }

        // 幂等去重优先于文本校验/限流：同一发送者 + client_msg_id 即使文本不同也返回原确认。
        if let Some(ack) = self.dedupe.lookup(sender, client_msg_id, now_ms) {
            return Ok(ChatSubmit {
                ack,
                normalized_text: None,
            });
        }

        let normalized = normalize_chat_text(raw_text).map_err(|e| match e {
            ChatTextError::Empty => ChatError::ChatEmpty,
            ChatTextError::TooLong { max } => ChatError::ChatTooLong { max },
        })?;

        let permit =
            self.limiter
                .try_take(member_key, now_ms)
                .map_err(|t| ChatError::ChatThrottled {
                    retry_after_ms: t.retry_after_ms,
                    limit_state: t.limit_state,
                    burst_count: t.burst_count,
                    reset_after_ms: t.reset_after_ms,
                })?;
        let _ = permit;

        let msg_id = self.next_msg_id;
        self.next_msg_id += 1;
        let ack = ChatAck {
            channel,
            client_msg_id: client_msg_id.to_owned(),
            msg_id,
            ts: now_ms,
            duplicate: false,
        };
        self.dedupe.insert(sender, ack.clone(), now_ms);
        Ok(ChatSubmit {
            ack,
            normalized_text: Some(normalized),
        })
    }

    /// 观众转玩家：迁移最近 24h 去重记录，并清零连续计数、保留剩余冷却。
    pub fn on_switch_role(&mut self, member_key: &str, old_sid: u32, new_pid: u8, now_ms: u64) {
        self.limiter.on_switch_role(member_key);
        self.dedupe
            .migrate_spectator_to_player(old_sid, new_pid, now_ms);
    }

    pub fn prune_dedupe(&mut self, now_ms: u64) -> usize {
        self.dedupe.prune_expired(now_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::CHAT_MAX_CHARS;

    const MEMBER: &str = "device-1";
    const KEY: &str = "device-1";

    #[test]
    fn burst_three_triggers_three_second_throttle_and_half_second_spacing() {
        let mut limiter = ChatLimiter::new();
        assert_eq!(
            limiter.try_take(KEY, 0).unwrap(),
            ChatPermit {
                limit_state: ChatLimitState::Normal,
                burst_count: 1,
                throttle_until_ms: None
            }
        );
        assert_eq!(limiter.try_take(KEY, 1000).unwrap().burst_count, 2);
        let third = limiter.try_take(KEY, 2000).unwrap();
        assert_eq!(third.limit_state, ChatLimitState::Throttled);
        assert_eq!(third.burst_count, 3);
        assert_eq!(third.throttle_until_ms, Some(5000));

        // 0.5 秒间隔内被拒，返回剩余等待与总解除时间；被拒不改变状态。
        assert_eq!(
            limiter.try_take(KEY, 2400),
            Err(ChatThrottled {
                retry_after_ms: 100,
                limit_state: ChatLimitState::Throttled,
                burst_count: 3,
                reset_after_ms: 2600
            })
        );
        assert_eq!(limiter.throttle_remaining_ms(KEY, 2400), Some(2600));
        // 满 0.5 秒放行 1 条，仍处于 3 秒限流期。
        let fourth = limiter.try_take(KEY, 2500).unwrap();
        assert_eq!(fourth.limit_state, ChatLimitState::Throttled);
        assert_eq!(fourth.throttle_until_ms, Some(5000));
        assert_eq!(
            limiter.try_take(KEY, 2700),
            Err(ChatThrottled {
                retry_after_ms: 300,
                limit_state: ChatLimitState::Throttled,
                burst_count: 3,
                reset_after_ms: 2300
            })
        );
        // 满 3 秒自动解除并恢复 3 条额度：新消息作为新一轮第 1 条。
        let after = limiter.try_take(KEY, 5000).unwrap();
        assert_eq!(after.limit_state, ChatLimitState::Normal);
        assert_eq!(after.burst_count, 1);
        assert_eq!(limiter.throttle_remaining_ms(KEY, 5000), None);
    }

    #[test]
    fn idle_over_three_seconds_resets_burst_but_exactly_three_is_still_burst() {
        let mut limiter = ChatLimiter::new();
        limiter.try_take(KEY, 0).unwrap();
        assert_eq!(limiter.try_take(KEY, 3000).unwrap().burst_count, 2);
        let third = limiter.try_take(KEY, 6000).unwrap();
        assert_eq!(third.burst_count, 3);
        assert_eq!(third.limit_state, ChatLimitState::Throttled);

        let mut reset = ChatLimiter::new();
        reset.try_take(KEY, 0).unwrap();
        let after_idle = reset.try_take(KEY, 3001).unwrap();
        assert_eq!(after_idle.burst_count, 1);
        assert_eq!(after_idle.limit_state, ChatLimitState::Normal);
        assert_eq!(reset.try_take(KEY, 4001).unwrap().burst_count, 2);
        assert_eq!(reset.try_take(KEY, 5001).unwrap().burst_count, 3);
    }

    #[test]
    fn rejected_text_and_duplicates_do_not_change_limiter_and_original_ack_is_reused() {
        let mut hub = ChatHub::new(ChatConfig::default());
        let ok1 = hub
            .submit(
                ChatSender::Player(2),
                MEMBER,
                ChatChannel::Player,
                RoomPhase::Playing,
                "  你好\n世界 ",
                "c1",
                0,
            )
            .unwrap();
        assert_eq!(ok1.normalized_text.as_deref(), Some("你好 世界"));
        assert_eq!(ok1.ack.msg_id, 1);
        assert!(!ok1.ack.duplicate);

        // chat_empty / chat_too_long 被拒，不影响限流计数。
        assert_eq!(
            hub.submit(
                ChatSender::Player(2),
                MEMBER,
                ChatChannel::Player,
                RoomPhase::Playing,
                " \n ",
                "empty",
                10
            ),
            Err(ChatError::ChatEmpty)
        );
        assert_eq!(
            hub.submit(
                ChatSender::Player(2),
                MEMBER,
                ChatChannel::Player,
                RoomPhase::Playing,
                &"a".repeat(CHAT_MAX_CHARS + 1),
                "long",
                20
            ),
            Err(ChatError::ChatTooLong {
                max: CHAT_MAX_CHARS
            })
        );
        let ok2 = hub
            .submit(
                ChatSender::Player(2),
                MEMBER,
                ChatChannel::Player,
                RoomPhase::Playing,
                "第二条",
                "c2",
                1000,
            )
            .unwrap();
        assert_eq!(ok2.ack.msg_id, 2);
        let ok3 = hub
            .submit(
                ChatSender::Player(2),
                MEMBER,
                ChatChannel::Player,
                RoomPhase::Playing,
                "第三条",
                "c3",
                2000,
            )
            .unwrap();
        assert_eq!(ok3.ack.msg_id, 3);
        assert_eq!(
            hub.limiter().throttle_remaining_ms(MEMBER, 2000),
            Some(3000)
        );

        // 幂等重复优先返回首次确认：即使此时处于限流期、文本不同，也不被拒绝/不消耗限流。
        let dup = hub
            .submit(
                ChatSender::Player(2),
                MEMBER,
                ChatChannel::Player,
                RoomPhase::Playing,
                "完全不同的新文本",
                "c1",
                2400,
            )
            .unwrap();
        assert_eq!(dup.ack.msg_id, 1);
        assert_eq!(dup.ack.ts, 0);
        assert!(dup.ack.duplicate);
        assert_eq!(dup.normalized_text, None);
        assert_eq!(hub.dedupe().len(), 3);

        // 重复请求没有占用限流额度：2400 若被计为消息应被拒；真实发送从 2500 起放行。
        let throttled = hub
            .submit(
                ChatSender::Player(2),
                MEMBER,
                ChatChannel::Player,
                RoomPhase::Playing,
                "太快了",
                "c4",
                2400,
            )
            .unwrap_err();
        assert_eq!(
            throttled,
            ChatError::ChatThrottled {
                retry_after_ms: 100,
                limit_state: ChatLimitState::Throttled,
                burst_count: 3,
                reset_after_ms: 2600
            }
        );
        let ok4 = hub
            .submit(
                ChatSender::Player(2),
                MEMBER,
                ChatChannel::Player,
                RoomPhase::Playing,
                "2500 可以发",
                "c5",
                2500,
            )
            .unwrap();
        assert_eq!(ok4.ack.msg_id, 4);
    }

    #[test]
    fn dedupe_is_scoped_by_sender_and_client_msg_id() {
        let mut hub = ChatHub::new(ChatConfig::default());
        let first = hub
            .submit(
                ChatSender::Player(2),
                "dev-a",
                ChatChannel::Player,
                RoomPhase::Playing,
                "甲",
                "same-id",
                0,
            )
            .unwrap();
        let other_sender = hub
            .submit(
                ChatSender::Player(3),
                "dev-b",
                ChatChannel::Player,
                RoomPhase::Playing,
                "乙",
                "same-id",
                1,
            )
            .unwrap();
        assert_ne!(first.ack.msg_id, other_sender.ack.msg_id);
        assert!(!other_sender.ack.duplicate);
        let dup = hub
            .submit(
                ChatSender::Player(2),
                "dev-a",
                ChatChannel::Player,
                RoomPhase::Playing,
                "被忽略的新文本",
                "same-id",
                2,
            )
            .unwrap();
        assert_eq!(
            dup.ack,
            ChatAck {
                channel: ChatChannel::Player,
                client_msg_id: "same-id".into(),
                msg_id: first.ack.msg_id,
                ts: 0,
                duplicate: true,
            }
        );
        assert_eq!(hub.dedupe().len(), 2);
    }

    #[test]
    fn dedupe_retains_24h_and_capacity_evicts_lru_with_warning_count() {
        let mut dedupe = ChatDedupe::default();
        let ack = |id: u64, cid: &str| ChatAck {
            channel: ChatChannel::Player,
            client_msg_id: cid.into(),
            msg_id: id,
            ts: 0,
            duplicate: false,
        };
        dedupe.insert(ChatSender::Player(2), ack(1, "old"), 0);
        assert_eq!(dedupe.prune_expired(CHAT_DEDUPE_RETENTION_MS), 0);
        assert_eq!(dedupe.prune_expired(CHAT_DEDUPE_RETENTION_MS + 1), 1);
        assert!(dedupe.is_empty());

        // 容量上限内强制 LRU：访问旧记录刷新 recent，但超容量时淘汰 last_used 最旧者。
        let mut lru = ChatDedupe::with_capacity(2);
        lru.insert(ChatSender::Player(2), ack(1, "a"), 100);
        lru.insert(ChatSender::Player(2), ack(2, "b"), 200);
        assert!(lru.lookup(ChatSender::Player(2), "a", 250).is_some());
        lru.insert(ChatSender::Player(2), ack(3, "c"), 300);
        assert_eq!(lru.len(), 2);
        assert_eq!(lru.last_forced_evictions(), 1);
        assert_eq!(lru.forced_evictions_total(), 1);
        // b 的 last_used 最旧被淘汰；a 仍命中且 duplicate=true。
        assert!(lru.lookup(ChatSender::Player(2), "b", 301).is_none());
        let dup_a = lru.lookup(ChatSender::Player(2), "a", 302).unwrap();
        assert!(dup_a.duplicate);
        assert_eq!(dup_a.msg_id, 1);
        assert!(lru.lookup(ChatSender::Player(2), "c", 303).is_some());
    }

    #[test]
    fn switch_role_migrates_recent_dedupe_and_resets_burst_while_keeping_cooldown() {
        // 迁移 + 冷却保留。
        let mut hub = ChatHub::new(ChatConfig::default());
        let first = hub
            .submit(
                ChatSender::Spectator(1),
                "dev-shared",
                ChatChannel::Spectator,
                RoomPhase::Playing,
                "观众消息",
                "spec-1",
                0,
            )
            .unwrap();
        hub.submit(
            ChatSender::Spectator(1),
            "dev-shared",
            ChatChannel::Spectator,
            RoomPhase::Playing,
            "二",
            "spec-2",
            1000,
        )
        .unwrap();
        hub.submit(
            ChatSender::Spectator(1),
            "dev-shared",
            ChatChannel::Spectator,
            RoomPhase::Playing,
            "三",
            "spec-3",
            2000,
        )
        .unwrap();
        assert_eq!(
            hub.limiter().throttle_remaining_ms("dev-shared", 2100),
            Some(2900)
        );
        hub.on_switch_role("dev-shared", 1, 3, 2100);
        // 迁移到 Player(3) 命名空间：同一 client_msg_id 重试返回原确认。
        let dup = hub
            .submit(
                ChatSender::Player(3),
                "dev-shared",
                ChatChannel::Lobby,
                RoomPhase::Lobby,
                "新文本",
                "spec-1",
                2200,
            )
            .unwrap();
        assert!(dup.ack.duplicate);
        assert_eq!(dup.ack.msg_id, first.ack.msg_id);
        assert_eq!(dup.ack.channel, ChatChannel::Spectator);
        assert!(
            hub.dedupe_mut()
                .lookup(ChatSender::Spectator(1), "spec-1", 2200)
                .is_none()
        );
        // 继承剩余冷却：2200 距上次成功 2000 只有 200ms，应被限流；2500 放行。
        assert!(matches!(
            hub.submit(
                ChatSender::Player(3),
                "dev-shared",
                ChatChannel::Lobby,
                RoomPhase::Lobby,
                "还太快",
                "p-1",
                2200
            ),
            Err(ChatError::ChatThrottled { .. })
        ));
        assert!(
            hub.submit(
                ChatSender::Player(3),
                "dev-shared",
                ChatChannel::Lobby,
                RoomPhase::Lobby,
                "2500 可以",
                "p-2",
                2500
            )
            .is_ok()
        );

        // 非限流状态下转职：连续计数清零，下一条从第 1 条重新累计。
        let mut limiter = ChatLimiter::new();
        assert_eq!(limiter.try_take("dev-x", 0).unwrap().burst_count, 1);
        limiter.on_switch_role("dev-x");
        let p1 = limiter.try_take("dev-x", 100).unwrap();
        assert_eq!(p1.burst_count, 1);
        assert_eq!(p1.limit_state, ChatLimitState::Normal);
        assert_eq!(limiter.try_take("dev-x", 1100).unwrap().burst_count, 2);
        let p3 = limiter.try_take("dev-x", 2100).unwrap();
        assert_eq!(p3.burst_count, 3);
        assert_eq!(p3.limit_state, ChatLimitState::Throttled);
    }

    #[test]
    fn chat_submit_enforces_switches_phase_and_channel_role() {
        // allow_chat=false 全员只读。
        let mut disabled = ChatHub::new(ChatConfig {
            allow_chat: false,
            lobby_channel: true,
        });
        assert_eq!(
            disabled.submit(
                ChatSender::Host,
                MEMBER,
                ChatChannel::Lobby,
                RoomPhase::Lobby,
                "hi",
                "m1",
                0
            ),
            Err(ChatError::ChatDisabled)
        );
        // allow_chat=true 但 lobby_channel=false：局内玩家频道仍可用，大厅返回 lobby_channel_disabled。
        let mut no_lobby = ChatHub::new(ChatConfig {
            allow_chat: true,
            lobby_channel: false,
        });
        assert_eq!(
            no_lobby.submit(
                ChatSender::Player(2),
                MEMBER,
                ChatChannel::Lobby,
                RoomPhase::Lobby,
                "hi",
                "m2",
                0
            ),
            Err(ChatError::LobbyChannelDisabled)
        );
        assert!(
            no_lobby
                .submit(
                    ChatSender::Player(2),
                    MEMBER,
                    ChatChannel::Player,
                    RoomPhase::Playing,
                    "局内可发",
                    "m3",
                    0
                )
                .is_ok()
        );

        let mut hub = ChatHub::new(ChatConfig::default());
        // 等待大厅不能用局内 chat；对局中不能用 lobby_chat；伪造频道被拒。
        assert_eq!(
            hub.submit(
                ChatSender::Player(2),
                MEMBER,
                ChatChannel::Player,
                RoomPhase::Lobby,
                "x",
                "p1",
                0
            ),
            Err(ChatError::NotSupported)
        );
        assert_eq!(
            hub.submit(
                ChatSender::Host,
                MEMBER,
                ChatChannel::Lobby,
                RoomPhase::Playing,
                "x",
                "l1",
                0
            ),
            Err(ChatError::NotInLobby)
        );
        assert_eq!(
            hub.submit(
                ChatSender::Spectator(1),
                MEMBER,
                ChatChannel::Player,
                RoomPhase::Playing,
                "x",
                "s1",
                0
            ),
            Err(ChatError::Forbidden)
        );
        assert_eq!(
            hub.submit(
                ChatSender::Player(2),
                MEMBER,
                ChatChannel::Spectator,
                RoomPhase::Playing,
                "x",
                "p2",
                0
            ),
            Err(ChatError::Forbidden)
        );
        // 观众可以旁观并进入大厅频道；玩家频道只有玩家/房主可发。
        assert!(
            hub.submit(
                ChatSender::Spectator(1),
                "dev-s",
                ChatChannel::Spectator,
                RoomPhase::Playing,
                "观众频道",
                "s2",
                0
            )
            .is_ok()
        );
        assert!(
            hub.submit(
                ChatSender::Spectator(1),
                "dev-s",
                ChatChannel::Lobby,
                RoomPhase::Lobby,
                "大厅频道",
                "s3",
                100
            )
            .is_ok()
        );
        assert!(
            hub.submit(
                ChatSender::Host,
                "dev-host",
                ChatChannel::Player,
                RoomPhase::Playing,
                "房主玩家频道",
                "h1",
                0
            )
            .is_ok()
        );
    }
}
