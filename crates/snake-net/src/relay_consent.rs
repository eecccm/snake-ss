//! 中继候选同意状态机（纯离线）：`relay_consent_req` / `relay_consent` / `relay_consent_pause` /
//! `relay_consent_resume` / `relay_elected` 的问答、30 秒超时、拒绝名单与下一候选推进。
//!
//! 对应方案 R117、R183 相关中继选举条目、§5.7、§10.1、§10.2、§21.1 第 15 条：
//! - 候选仅限在线、公网可达、非房主、桌面端玩家；已在本房间 `relay_rejected[]` 或当前已选中继的
//!   候选不再询问；候选列表由调用方每次传入并保留（本模块按 pid 最小者优先，保证确定性）；
//! - `relay_auto_accept=true` 的候选无需弹窗：不发送 `relay_consent_req`，直接输出
//!   `relay_elected(auto=true)`；默认 `false` 必须等待 `relay_consent(accept)`；
//! - 对局进行中（`in_match=true`）需要弹窗时，在发送 `relay_consent_req` 前先广播
//!   `relay_consent_pause(room_id, request_id, candidate_pid, expires_ms=now+30000,
//!   reason="relay_consent")`；等待大厅阶段（`in_match=false`）不发送 pause；
//! - 候选回应或 30 秒 `tick` 超时：先广播 `relay_consent_resume(room_id, request_id,
//!   result=accepted|rejected|timeout, next_candidate)`；同意 → `relay_elected(peer_id, addr)`
//!   且 `next_candidate=false`；拒绝/超时 → 加入本房间拒绝名单，若仍有下一候选则
//!   `next_candidate=true` 并立即推进：下一候选若自动同意直接 `relay_elected(auto=true)`，否则
//!   创建新 `request_id` 与新 30 秒期限，对局中再次先 `relay_consent_pause` 再发 req；
//! - 迟到回应（已超时/已结束的 `request_id` 或超时边界 `now >= expires_ms`）返回
//!   `RelayConsentError::LateResponse` 且不改变状态、不产生二次结算；错误候选返回
//!   `CandidateMismatch`；无活动请求时更早/更大 `request_id` 返回 `NoActiveRequest`。
//!
//! 边界：不生成 `relay_changed`、不执行路径切换/内嵌 relay 启动、不选举多个同时中继、不写录像、
//! 不做真实发送与计时器；与 `pause::PauseCoordinator` 的接线（收到 `Pause`/`Resume` 事件时调用
//! `relay_consent_begin/end`）由会话层完成；不实现手动自建中继地址输入。

use crate::messages::{
    RelayConsentPause, RelayConsentReq, RelayConsentResult, RelayConsentResume, RelayElected,
    RelayPauseReason,
};
use std::collections::BTreeSet;

/// 中继同意弹窗 30 秒超时（毫秒）。
pub const RELAY_CONSENT_TIMEOUT_MS: u64 = 30_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayCandidate {
    pub pid: u8,
    pub addr: String,
    pub online: bool,
    pub public_reachable: bool,
    pub is_host: bool,
    pub is_desktop: bool,
    pub auto_accept: bool,
}

impl RelayCandidate {
    fn eligible(&self) -> bool {
        self.online && self.public_reachable && !self.is_host && self.is_desktop
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayConsentEvent {
    /// 广播 `relay_consent_pause`（仅对局中需弹窗时）。
    Pause(RelayConsentPause),
    /// 主机向候选单播 `relay_consent_req`。
    Request {
        candidate_pid: u8,
        msg: RelayConsentReq,
    },
    /// 广播 `relay_consent_resume`。
    Resume(RelayConsentResume),
    /// 广播 `relay_elected`。
    Elected(RelayElected),
    /// 没有任何可选候选（例如全部被拒/不满足条件），调用方提示手动填写自建中继。
    Exhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayConsentError {
    NoActiveRequest,
    CandidateMismatch,
    LateResponse,
}

#[derive(Debug, Clone)]
struct ActiveConsent {
    request_id: u32,
    candidate_pid: u8,
    addr: String,
    expires_ms: u64,
    in_match: bool,
}

/// 单房间中继候选同意管理器。
#[derive(Debug, Clone)]
pub struct RelayConsentManager {
    room_id: String,
    host_pubkey: String,
    rejected: BTreeSet<u8>,
    elected: Option<(u8, String)>,
    active: Option<ActiveConsent>,
    last_request_id: u32,
}

impl RelayConsentManager {
    pub fn new(room_id: impl Into<String>, host_pubkey: impl Into<String>) -> Self {
        Self {
            room_id: room_id.into(),
            host_pubkey: host_pubkey.into(),
            rejected: BTreeSet::new(),
            elected: None,
            active: None,
            last_request_id: 0,
        }
    }

    pub fn rejected_pids(&self) -> Vec<u8> {
        self.rejected.iter().copied().collect()
    }

    pub fn elected(&self) -> Option<(u8, &str)> {
        self.elected
            .as_ref()
            .map(|(pid, addr)| (*pid, addr.as_str()))
    }

    pub fn active_request(&self) -> Option<(u32, u8, u64)> {
        self.active
            .as_ref()
            .map(|a| (a.request_id, a.candidate_pid, a.expires_ms))
    }

    /// 当前是否有等待回应的弹窗请求。
    pub fn is_waiting(&self) -> bool {
        self.active.is_some()
    }

    /// 开始/重新评估一次中继选举：从候选列表选出最小 pid 的合格者。
    /// 有活动弹窗请求时不做任何事并返回空；无候选返回 `Exhausted`。
    pub fn start(
        &mut self,
        now_ms: u64,
        in_match: bool,
        candidates: &[RelayCandidate],
    ) -> Vec<RelayConsentEvent> {
        if self.active.is_some() {
            return Vec::new();
        }
        let Some(next) = self.pick_next(candidates) else {
            return vec![RelayConsentEvent::Exhausted];
        };
        self.ask(&next, now_ms, in_match)
    }

    /// 处理候选的 `relay_consent(request_id, accept)`；拒绝后自动推进下一候选。
    pub fn on_consent(
        &mut self,
        request_id: u32,
        candidate_pid: u8,
        accept: bool,
        now_ms: u64,
        candidates: &[RelayCandidate],
    ) -> Result<Vec<RelayConsentEvent>, RelayConsentError> {
        let Some(active) = self.active.as_ref() else {
            return Err(if request_id <= self.last_request_id {
                RelayConsentError::LateResponse
            } else {
                RelayConsentError::NoActiveRequest
            });
        };
        if active.request_id != request_id {
            return Err(if request_id < active.request_id {
                RelayConsentError::LateResponse
            } else {
                RelayConsentError::NoActiveRequest
            });
        }
        if active.candidate_pid != candidate_pid {
            return Err(RelayConsentError::CandidateMismatch);
        }
        if now_ms >= active.expires_ms {
            // 超时边界及之后的回应按迟到丢弃；由 tick 产生 timeout 结算。
            return Err(RelayConsentError::LateResponse);
        }
        let active = self.active.take().expect("checked above");
        if accept {
            let mut events = vec![RelayConsentEvent::Resume(RelayConsentResume {
                room_id: self.room_id.clone(),
                request_id: active.request_id,
                result: RelayConsentResult::Accepted,
                next_candidate: false,
            })];
            self.elected = Some((active.candidate_pid, active.addr.clone()));
            events.push(RelayConsentEvent::Elected(RelayElected {
                peer_id: active.candidate_pid,
                addr: active.addr,
                auto: None,
            }));
            Ok(events)
        } else {
            self.rejected.insert(active.candidate_pid);
            Ok(self.settle_rejected(active, RelayConsentResult::Rejected, now_ms, candidates))
        }
    }

    /// 推进 30 秒超时：到期则按拒绝处理（加入拒绝名单）并自动推进下一候选；
    /// 未到期或无活动请求返回空。
    pub fn tick(&mut self, now_ms: u64, candidates: &[RelayCandidate]) -> Vec<RelayConsentEvent> {
        let Some(active) = self.active.as_ref() else {
            return Vec::new();
        };
        if now_ms < active.expires_ms {
            return Vec::new();
        }
        let active = self.active.take().expect("checked above");
        self.rejected.insert(active.candidate_pid);
        self.settle_rejected(active, RelayConsentResult::Timeout, now_ms, candidates)
    }

    fn settle_rejected(
        &mut self,
        active: ActiveConsent,
        result: RelayConsentResult,
        now_ms: u64,
        candidates: &[RelayCandidate],
    ) -> Vec<RelayConsentEvent> {
        let next = self.pick_next(candidates);
        let mut events = vec![RelayConsentEvent::Resume(RelayConsentResume {
            room_id: self.room_id.clone(),
            request_id: active.request_id,
            result,
            next_candidate: next.is_some(),
        })];
        if let Some(next) = next {
            events.extend(self.ask(&next, now_ms, active.in_match));
        }
        events
    }

    fn pick_next(&self, candidates: &[RelayCandidate]) -> Option<RelayCandidate> {
        let next = candidates
            .iter()
            .filter(|c| c.eligible())
            .filter(|c| !self.rejected.contains(&c.pid))
            .filter(|c| self.elected.as_ref().is_none_or(|(pid, _)| *pid != c.pid))
            .min_by_key(|c| c.pid)?;
        Some(next.clone())
    }

    fn ask(&mut self, c: &RelayCandidate, now_ms: u64, in_match: bool) -> Vec<RelayConsentEvent> {
        if c.auto_accept {
            self.elected = Some((c.pid, c.addr.clone()));
            return vec![RelayConsentEvent::Elected(RelayElected {
                peer_id: c.pid,
                addr: c.addr.clone(),
                auto: Some(true),
            })];
        }
        self.last_request_id = self.last_request_id.saturating_add(1);
        let request_id = self.last_request_id;
        let expires_ms = now_ms.saturating_add(RELAY_CONSENT_TIMEOUT_MS);
        let mut events = Vec::new();
        if in_match {
            events.push(RelayConsentEvent::Pause(RelayConsentPause {
                room_id: self.room_id.clone(),
                request_id,
                candidate_pid: c.pid,
                expires_ms,
                reason: RelayPauseReason::RelayConsent,
            }));
        }
        events.push(RelayConsentEvent::Request {
            candidate_pid: c.pid,
            msg: RelayConsentReq {
                room_id: self.room_id.clone(),
                host_pubkey: self.host_pubkey.clone(),
                expires_ms,
                request_id,
            },
        });
        self.active = Some(ActiveConsent {
            request_id,
            candidate_pid: c.pid,
            addr: c.addr.clone(),
            expires_ms,
            in_match,
        });
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(pid: u8, auto_accept: bool) -> RelayCandidate {
        RelayCandidate {
            pid,
            addr: format!("10.0.0.{pid}:41000"),
            online: true,
            public_reachable: true,
            is_host: false,
            is_desktop: true,
            auto_accept,
        }
    }

    fn manager() -> RelayConsentManager {
        RelayConsentManager::new("room-1", "host-pub")
    }

    #[test]
    fn ineligible_candidates_are_skipped_and_auto_accept_elects_without_popup() {
        let mut m = manager();
        let mut host = cand(1, false);
        host.is_host = true;
        let mut offline = cand(2, false);
        offline.online = false;
        let mut lan_only = cand(3, false);
        lan_only.public_reachable = false;
        let mut mobile = cand(4, false);
        mobile.is_desktop = false;
        let auto = cand(5, true);
        let events = m.start(1_000, true, &[host, offline, lan_only, mobile, auto]);
        assert_eq!(events.len(), 1);
        match &events[0] {
            RelayConsentEvent::Elected(e) => {
                assert_eq!(e.peer_id, 5);
                assert_eq!(e.addr, "10.0.0.5:41000");
                assert_eq!(e.auto, Some(true));
            }
            other => panic!("expected relay_elected, got {other:?}"),
        }
        assert_eq!(m.elected(), Some((5, "10.0.0.5:41000")));
        assert!(!m.is_waiting());
        // 无其他合格候选。
        assert_eq!(
            m.start(2_000, true, &[cand(5, true)]),
            vec![RelayConsentEvent::Exhausted]
        );
    }

    #[test]
    fn in_match_popup_emits_pause_then_request_and_accept_resumes_and_elects() {
        let mut m = manager();
        let candidates = [cand(2, false), cand(3, false)];
        let events = m.start(1_000, true, &candidates);
        assert_eq!(events.len(), 2);
        match &events[0] {
            RelayConsentEvent::Pause(p) => {
                assert_eq!(p.room_id, "room-1");
                assert_eq!(p.request_id, 1);
                assert_eq!(p.candidate_pid, 2);
                assert_eq!(p.expires_ms, 31_000);
                assert_eq!(p.reason, RelayPauseReason::RelayConsent);
            }
            other => panic!("expected pause, got {other:?}"),
        }
        match &events[1] {
            RelayConsentEvent::Request { candidate_pid, msg } => {
                assert_eq!(*candidate_pid, 2);
                assert_eq!(msg.room_id, "room-1");
                assert_eq!(msg.host_pubkey, "host-pub");
                assert_eq!(msg.expires_ms, 31_000);
                assert_eq!(msg.request_id, 1);
            }
            other => panic!("expected request, got {other:?}"),
        }
        assert_eq!(m.active_request(), Some((1, 2, 31_000)));
        // 重复 start 在等待期间无操作。
        assert!(m.start(2_000, true, &candidates).is_empty());

        assert_eq!(
            m.on_consent(1, 3, true, 5_000, &candidates),
            Err(RelayConsentError::CandidateMismatch)
        );
        assert_eq!(
            m.on_consent(9, 2, true, 5_000, &candidates),
            Err(RelayConsentError::NoActiveRequest)
        );
        assert_eq!(
            m.on_consent(1, 2, true, 31_000, &candidates),
            Err(RelayConsentError::LateResponse)
        );
        assert!(m.is_waiting()); // 迟到回复不改变状态，等 tick 超时结算

        let events = m.on_consent(1, 2, true, 30_999, &candidates).unwrap();
        assert_eq!(events.len(), 2);
        match &events[0] {
            RelayConsentEvent::Resume(r) => {
                assert_eq!(r.room_id, "room-1");
                assert_eq!(r.request_id, 1);
                assert_eq!(r.result, RelayConsentResult::Accepted);
                assert!(!r.next_candidate);
            }
            other => panic!("expected resume, got {other:?}"),
        }
        match &events[1] {
            RelayConsentEvent::Elected(e) => {
                assert_eq!(e.peer_id, 2);
                assert_eq!(e.addr, "10.0.0.2:41000");
                assert_eq!(e.auto, None);
            }
            other => panic!("expected elected, got {other:?}"),
        }
        assert_eq!(m.elected(), Some((2, "10.0.0.2:41000")));
        assert!(!m.is_waiting());
        assert!(m.rejected_pids().is_empty());
        // 已结束请求的迟到回复不会再结算。
        assert_eq!(
            m.on_consent(1, 2, true, 31_500, &candidates),
            Err(RelayConsentError::LateResponse)
        );
    }

    #[test]
    fn reject_moves_to_next_candidate_with_new_pause_and_request() {
        let mut m = manager();
        let candidates = [cand(2, false), cand(3, false), cand(4, false)];
        m.start(0, true, &candidates);
        let events = m.on_consent(1, 2, false, 10_000, &candidates).unwrap();
        assert_eq!(m.rejected_pids(), vec![2]);
        match &events[0] {
            RelayConsentEvent::Resume(r) => {
                assert_eq!(r.request_id, 1);
                assert_eq!(r.result, RelayConsentResult::Rejected);
                assert!(r.next_candidate);
            }
            other => panic!("expected resume, got {other:?}"),
        }
        match &events[1] {
            RelayConsentEvent::Pause(p) => {
                assert_eq!(p.request_id, 2);
                assert_eq!(p.candidate_pid, 3);
                assert_eq!(p.expires_ms, 40_000);
                assert_eq!(p.reason, RelayPauseReason::RelayConsent);
            }
            other => panic!("expected pause, got {other:?}"),
        }
        match &events[2] {
            RelayConsentEvent::Request { candidate_pid, msg } => {
                assert_eq!(*candidate_pid, 3);
                assert_eq!(msg.request_id, 2);
                assert_eq!(msg.expires_ms, 40_000);
                assert_eq!(msg.room_id, "room-1");
            }
            other => panic!("expected request, got {other:?}"),
        }
        assert_eq!(m.active_request(), Some((2, 3, 40_000)));
        // 对已结束的 request 1 再回复是迟到，不改变当前请求。
        assert_eq!(
            m.on_consent(1, 2, true, 11_000, &candidates),
            Err(RelayConsentError::LateResponse)
        );
        assert_eq!(m.active_request(), Some((2, 3, 40_000)));

        // 候选 3 超时：进入拒绝名单、推进候选 4。
        assert!(m.tick(39_999, &candidates).is_empty());
        let events = m.tick(40_000, &candidates);
        assert_eq!(m.rejected_pids(), vec![2, 3]);
        match &events[0] {
            RelayConsentEvent::Resume(r) => {
                assert_eq!(r.request_id, 2);
                assert_eq!(r.result, RelayConsentResult::Timeout);
                assert!(r.next_candidate);
            }
            other => panic!("expected resume, got {other:?}"),
        }
        match &events[2] {
            RelayConsentEvent::Request { candidate_pid, msg } => {
                assert_eq!(*candidate_pid, 4);
                assert_eq!(msg.request_id, 3);
                assert_eq!(msg.expires_ms, 70_000);
            }
            other => panic!("expected request, got {other:?}"),
        }
        // 超时后重放 tick 不二次结算。
        assert!(m.tick(40_001, &candidates).is_empty());

        // 候选 4 也拒绝：无下一候选 → resume(next_candidate=false)，之后 start 返回 Exhausted。
        let events = m.on_consent(3, 4, false, 50_000, &candidates).unwrap();
        assert_eq!(events.len(), 1);
        match &events[0] {
            RelayConsentEvent::Resume(r) => {
                assert_eq!(r.request_id, 3);
                assert_eq!(r.result, RelayConsentResult::Rejected);
                assert!(!r.next_candidate);
            }
            other => panic!("expected resume, got {other:?}"),
        }
        assert_eq!(m.rejected_pids(), vec![2, 3, 4]);
        assert!(!m.is_waiting());
        assert_eq!(
            m.start(60_000, true, &candidates),
            vec![RelayConsentEvent::Exhausted]
        );
    }

    #[test]
    fn auto_accept_next_candidate_elects_immediately_after_reject() {
        let mut m = manager();
        let candidates = [cand(2, false), cand(3, true), cand(4, false)];
        m.start(0, true, &candidates);
        let events = m.on_consent(1, 2, false, 1_000, &candidates).unwrap();
        assert_eq!(events.len(), 2);
        match &events[0] {
            RelayConsentEvent::Resume(r) => {
                assert_eq!(r.result, RelayConsentResult::Rejected);
                assert!(r.next_candidate);
            }
            other => panic!("expected resume, got {other:?}"),
        }
        match &events[1] {
            RelayConsentEvent::Elected(e) => {
                assert_eq!(e.peer_id, 3);
                assert_eq!(e.auto, Some(true));
            }
            other => panic!("expected elected, got {other:?}"),
        }
        assert!(!m.is_waiting());
        assert_eq!(m.elected(), Some((3, "10.0.0.3:41000")));
        // 只有拒绝者 2，自动同意者不算拒绝。
        assert_eq!(m.rejected_pids(), vec![2]);
    }

    #[test]
    fn lobby_mode_asks_without_pause_and_timeout_settles_at_30s() {
        let mut m = manager();
        let candidates = [cand(2, false)];
        let events = m.start(1_000, false, &candidates);
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], RelayConsentEvent::Request { .. }));
        let events = m.tick(31_000, &candidates);
        assert_eq!(events.len(), 1);
        match &events[0] {
            RelayConsentEvent::Resume(r) => {
                assert_eq!(r.result, RelayConsentResult::Timeout);
                assert!(!r.next_candidate);
            }
            other => panic!("expected resume, got {other:?}"),
        }
        assert_eq!(m.rejected_pids(), vec![2]);
        assert!(!m.is_waiting());
        // 超时后候选迟到同意无效。
        assert_eq!(
            m.on_consent(1, 2, true, 31_001, &candidates),
            Err(RelayConsentError::LateResponse)
        );
        assert_eq!(m.elected(), None);
    }

    #[test]
    fn elected_candidate_is_skipped_on_relay_reevaluation() {
        let mut m = manager();
        let candidates = [cand(2, false), cand(3, false)];
        m.start(0, true, &candidates);
        m.on_consent(1, 2, true, 1_000, &candidates).unwrap();
        // 重新选举时跳过当前已选中继 2，直接询问 3。
        let events = m.start(2_000, true, &candidates);
        assert_eq!(events.len(), 2);
        match &events[1] {
            RelayConsentEvent::Request { candidate_pid, msg } => {
                assert_eq!(*candidate_pid, 3);
                assert_eq!(msg.request_id, 2);
                assert_eq!(msg.expires_ms, 32_000);
            }
            other => panic!("expected request, got {other:?}"),
        }
    }
}
