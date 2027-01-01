//! 握手防暴力与连接层限流（纯内存、假时钟可测）。
//!
//! 对应方案 v6.4：R164 / R169 / R196 / R197 / R208 与 §10.2 第 5 条。
//! - 每条连接 PSK 最多失败 5 次：前 4 次分别退避 1/2/4/8 秒，第 5 次关闭连接；
//! - 设备级 PSK 失败：按 `device_id` 跨连接累计，固定 24 小时周期（自首次失败起算）；
//!   周期内每满 5 次触发 60→120→240→480→900 秒冷却；周期到期立即清空计数、档位与剩余冷却；
//!   认证成功清零；
//! - IP 新建连接防洪：固定 10 秒全局窗口（按主机单调时钟对齐），每 IP 每窗口 ≤60 次新建、
//!   同时在途未认证 ≤32；超出返回 `connection_rate_limited(retry_after_ms)`（1~5 秒）；
//! - 同 IP `pop_invalid` 连续计数：连续满 10 次触发 5 秒连接层冷却，计数清零；
//!   任一成功 PoP/认证立即清零；不按 IP 封 PSK、不连坐其他设备、不中断已认证连接。

use std::collections::HashMap;

pub const PSK_MAX_FAILS_PER_CONN: u8 = 5;
pub const PSK_BACKOFF_MS: [u64; 4] = [1_000, 2_000, 4_000, 8_000];
pub const PSK_CYCLE_MS: u64 = 24 * 60 * 60 * 1_000;
pub const PSK_FAILS_PER_COOLDOWN: u32 = 5;
pub const PSK_COOLDOWN_STEPS_MS: [u64; 5] = [60_000, 120_000, 240_000, 480_000, 900_000];

pub const IP_NEW_CONN_WINDOW_MS: u64 = 10_000;
pub const IP_NEW_CONN_LIMIT: u32 = 60;
pub const IP_UNAUTH_LIMIT: u32 = 32;
pub const IP_POP_INVALID_LIMIT: u32 = 10;
pub const IP_POP_COOLDOWN_MS: u64 = 5_000;

// ---------------------------------------------------------------------------
// 单连接 PSK 失败状态
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionPskBlock {
    Closed,
    Backoff { retry_after_ms: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionFailureOutcome {
    Backoff { failures: u8, retry_after_ms: u64 },
    Closed { failures: u8 },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectionPskGuard {
    failures: u8,
    backoff_until_ms: Option<u64>,
    closed: bool,
}

impl ConnectionPskGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn failures(&self) -> u8 {
        self.failures
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// 是否可以发起一次 PSK 校验（退避期未满或连接已关闭时拒绝）。
    pub fn can_attempt(&self, now_ms: u64) -> Result<(), ConnectionPskBlock> {
        if self.closed {
            return Err(ConnectionPskBlock::Closed);
        }
        if let Some(until) = self.backoff_until_ms {
            if now_ms < until {
                return Err(ConnectionPskBlock::Backoff {
                    retry_after_ms: until - now_ms,
                });
            }
        }
        Ok(())
    }

    /// 记录一次 PSK 校验失败：前 4 次进入 1/2/4/8 秒退避，第 5 次关闭连接。
    pub fn record_failure(&mut self, now_ms: u64) -> ConnectionFailureOutcome {
        if self.closed {
            return ConnectionFailureOutcome::Closed {
                failures: self.failures,
            };
        }
        self.failures = self.failures.saturating_add(1);
        if self.failures >= PSK_MAX_FAILS_PER_CONN {
            self.closed = true;
            self.backoff_until_ms = None;
            ConnectionFailureOutcome::Closed {
                failures: self.failures,
            }
        } else {
            let retry_after_ms = PSK_BACKOFF_MS[(self.failures - 1) as usize];
            self.backoff_until_ms = Some(now_ms.saturating_add(retry_after_ms));
            ConnectionFailureOutcome::Backoff {
                failures: self.failures,
                retry_after_ms,
            }
        }
    }

    pub fn auth_success(&mut self) {
        self.backoff_until_ms = None;
    }
}

// ---------------------------------------------------------------------------
// 设备级 PSK 失败累计与冷却
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceFailureOutcome {
    pub failures_in_cycle: u32,
    pub cooldown_triggered_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default)]
struct DevicePskEntry {
    cycle_start_ms: u64,
    failures_in_cycle: u32,
    cooldown_tier: u8,
    cooldown_until_ms: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct DevicePskGuard {
    entries: HashMap<String, DevicePskEntry>,
}

impl DevicePskGuard {
    pub fn new() -> Self {
        Self::default()
    }

    fn purge_if_cycle_expired(&mut self, device_id: &str, now_ms: u64) {
        let expired = self
            .entries
            .get(device_id)
            .is_some_and(|e| now_ms >= e.cycle_start_ms.saturating_add(PSK_CYCLE_MS));
        if expired {
            // 周期到期：累计、冷却档位与剩余冷却全部清空（v6.3 Q10 A）。
            self.entries.remove(device_id);
        }
    }

    /// 冷却检查：Err(retry_after_ms) 表示当前处于设备级冷却，应拒绝 `psk_rate_limited`。
    pub fn check(&mut self, device_id: &str, now_ms: u64) -> Result<(), u64> {
        self.purge_if_cycle_expired(device_id, now_ms);
        if let Some(entry) = self.entries.get_mut(device_id) {
            if let Some(until) = entry.cooldown_until_ms {
                if now_ms < until {
                    return Err(until - now_ms);
                }
                entry.cooldown_until_ms = None;
            }
        }
        Ok(())
    }

    /// 记录一次 PSK 校验失败（按 device_id 跨连接累计）。
    pub fn record_failure(&mut self, device_id: &str, now_ms: u64) -> DeviceFailureOutcome {
        self.purge_if_cycle_expired(device_id, now_ms);
        let entry = self
            .entries
            .entry(device_id.to_owned())
            .or_insert(DevicePskEntry {
                cycle_start_ms: now_ms,
                ..DevicePskEntry::default()
            });
        entry.failures_in_cycle = entry.failures_in_cycle.saturating_add(1);
        let mut cooldown_triggered_ms = None;
        if entry.failures_in_cycle % PSK_FAILS_PER_COOLDOWN == 0 {
            let tier = (entry.cooldown_tier as usize).min(PSK_COOLDOWN_STEPS_MS.len() - 1);
            let duration = PSK_COOLDOWN_STEPS_MS[tier];
            entry.cooldown_tier = entry.cooldown_tier.saturating_add(1);
            entry.cooldown_until_ms = Some(now_ms.saturating_add(duration));
            cooldown_triggered_ms = Some(duration);
        }
        DeviceFailureOutcome {
            failures_in_cycle: entry.failures_in_cycle,
            cooldown_triggered_ms,
        }
    }

    /// 认证成功：清零该设备的周期累计、冷却档位与剩余冷却。
    pub fn auth_success(&mut self, device_id: &str) {
        self.entries.remove(device_id);
    }

    /// 查询当前周期内累计失败次数（到期自动视为 0，不触发冷却）。
    pub fn failures_in_cycle(&mut self, device_id: &str, now_ms: u64) -> u32 {
        self.purge_if_cycle_expired(device_id, now_ms);
        self.entries
            .get(device_id)
            .map(|e| e.failures_in_cycle)
            .unwrap_or(0)
    }
}

// ---------------------------------------------------------------------------
// IP 新建连接防洪与 pop_invalid 连续计数
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpReject {
    pub retry_after_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PopInvalidOutcome {
    pub consecutive: u32,
    pub cooldown_triggered: bool,
}

#[derive(Debug, Default)]
pub struct IpConnGuard {
    window_index: Option<u64>,
    new_conns: HashMap<String, u32>,
    unauth: HashMap<String, u32>,
    pop_invalid_consecutive: HashMap<String, u32>,
    pop_cooldown_until_ms: HashMap<String, u64>,
}

impl IpConnGuard {
    pub fn new() -> Self {
        Self::default()
    }

    fn roll_window(&mut self, now_ms: u64) {
        let wi = now_ms / IP_NEW_CONN_WINDOW_MS;
        if self.window_index != Some(wi) {
            self.window_index = Some(wi);
            self.new_conns.clear();
        }
    }

    /// 到下一个全局 10 秒窗口边界的剩余毫秒，按协议钳制到 1~5 秒。
    fn retry_until_boundary(now_ms: u64) -> u64 {
        let next = (now_ms / IP_NEW_CONN_WINDOW_MS + 1) * IP_NEW_CONN_WINDOW_MS;
        next.saturating_sub(now_ms).clamp(1_000, 5_000)
    }

    fn pop_cooldown_remaining(&mut self, ip: &str, now_ms: u64) -> Option<u64> {
        if let Some(&until) = self.pop_cooldown_until_ms.get(ip) {
            if now_ms < until {
                return Some(until - now_ms);
            }
            self.pop_cooldown_until_ms.remove(ip);
            self.pop_invalid_consecutive.remove(ip);
        }
        None
    }

    /// 尝试接受一条新连接（在建连入口调用）。
    ///
    /// 检查顺序：IP 的 `pop_invalid` 冷却 → 全局 10 秒窗口内新建数 → 同时未认证数。
    /// 通过后计入新建数与未认证数；认证成功或未认证关闭时调用 `release_unauth` 归还未认证名额。
    pub fn try_new_connection(&mut self, ip: &str, now_ms: u64) -> Result<(), IpReject> {
        if let Some(remaining) = self.pop_cooldown_remaining(ip, now_ms) {
            return Err(IpReject {
                retry_after_ms: remaining,
            });
        }
        self.roll_window(now_ms);
        let new_count = *self.new_conns.get(ip).unwrap_or(&0);
        if new_count >= IP_NEW_CONN_LIMIT {
            return Err(IpReject {
                retry_after_ms: Self::retry_until_boundary(now_ms),
            });
        }
        let unauth_count = *self.unauth.get(ip).unwrap_or(&0);
        if unauth_count >= IP_UNAUTH_LIMIT {
            return Err(IpReject {
                retry_after_ms: Self::retry_until_boundary(now_ms),
            });
        }
        *self.new_conns.entry(ip.to_owned()).or_insert(0) += 1;
        *self.unauth.entry(ip.to_owned()).or_insert(0) += 1;
        Ok(())
    }

    /// 未认证连接关闭或认证成功时归还“同时未认证连接”名额（可重复调用也安全）。
    pub fn release_unauth(&mut self, ip: &str) {
        if let Some(count) = self.unauth.get_mut(ip) {
            if *count > 0 {
                *count -= 1;
            }
            if *count == 0 {
                self.unauth.remove(ip);
            }
        }
    }

    /// 任一成功 PoP/认证：清零该 IP 的连续 `pop_invalid` 计数（不提前结束已触发的 5 秒新连接冷却）。
    pub fn on_pop_success(&mut self, ip: &str) {
        self.pop_invalid_consecutive.remove(ip);
    }

    /// 记录一次 `pop_invalid`；连续满 10 次触发 5 秒连接层冷却并清零连续计数。
    pub fn on_pop_invalid(&mut self, ip: &str, now_ms: u64) -> PopInvalidOutcome {
        let count = self.pop_invalid_consecutive.entry(ip.to_owned()).or_insert(0);
        *count = count.saturating_add(1);
        if *count >= IP_POP_INVALID_LIMIT {
            *count = 0;
            self.pop_cooldown_until_ms
                .insert(ip.to_owned(), now_ms.saturating_add(IP_POP_COOLDOWN_MS));
            PopInvalidOutcome {
                consecutive: 0,
                cooldown_triggered: true,
            }
        } else {
            PopInvalidOutcome {
                consecutive: *count,
                cooldown_triggered: false,
            }
        }
    }

    pub fn pop_cooldown_remaining_ms(&mut self, ip: &str, now_ms: u64) -> Option<u64> {
        self.pop_cooldown_remaining(ip, now_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_psk_backoff_and_close() {
        let mut g = ConnectionPskGuard::new();
        assert_eq!(g.can_attempt(0), Ok(()));
        let expect = [
            ConnectionFailureOutcome::Backoff {
                failures: 1,
                retry_after_ms: 1_000,
            },
            ConnectionFailureOutcome::Backoff {
                failures: 2,
                retry_after_ms: 2_000,
            },
            ConnectionFailureOutcome::Backoff {
                failures: 3,
                retry_after_ms: 4_000,
            },
            ConnectionFailureOutcome::Backoff {
                failures: 4,
                retry_after_ms: 8_000,
            },
        ];
        let mut now = 0u64;
        for (i, want) in expect.iter().enumerate() {
            assert_eq!(g.record_failure(now), *want, "failure {}", i + 1);
            assert_eq!(
                g.can_attempt(now),
                Err(ConnectionPskBlock::Backoff {
                    retry_after_ms: want_retry(want)
                })
            );
            let wait = want_retry(want);
            assert_eq!(
                g.can_attempt(now + wait - 1),
                Err(ConnectionPskBlock::Backoff { retry_after_ms: 1 })
            );
            assert_eq!(g.can_attempt(now + wait), Ok(()));
            now += wait;
        }
        assert_eq!(
            g.record_failure(now),
            ConnectionFailureOutcome::Closed { failures: 5 }
        );
        assert!(g.is_closed());
        assert_eq!(g.can_attempt(now + 1_000_000), Err(ConnectionPskBlock::Closed));
    }

    fn want_retry(o: &ConnectionFailureOutcome) -> u64 {
        match o {
            ConnectionFailureOutcome::Backoff { retry_after_ms, .. } => *retry_after_ms,
            ConnectionFailureOutcome::Closed { .. } => 0,
        }
    }

    #[test]
    fn device_psk_fixed_24h_cycle_and_cooldown_tiers() {
        let mut g = DevicePskGuard::new();
        let dev = "dev-a";
        let t0 = 1_000_000u64;
        let mut now = t0;
        let tiers = [60_000u64, 120_000, 240_000, 480_000, 900_000, 900_000];
        let mut tier_idx = 0usize;
        for n in 1..=30u32 {
            now += 1;
            let out = g.record_failure(dev, now);
            assert_eq!(out.failures_in_cycle, n);
            if n % 5 == 0 {
                let expect_cd = tiers[tier_idx];
                tier_idx += 1;
                assert_eq!(out.cooldown_triggered_ms, Some(expect_cd), "第 {n} 次失败");
                assert_eq!(g.check(dev, now), Err(expect_cd));
                assert_eq!(g.check(dev, now + expect_cd - 1), Err(1));
                now += expect_cd;
                assert_eq!(g.check(dev, now), Ok(()));
            } else {
                assert_eq!(out.cooldown_triggered_ms, None);
                assert_eq!(g.check(dev, now), Ok(()));
            }
        }
        // 其他设备不受影响
        assert_eq!(g.check("dev-b", now), Ok(()));
        assert_eq!(g.failures_in_cycle("dev-b", now), 0);

        // 固定周期：首次失败 t0+1 起算 24h，到期立即清空冷却与档位
        let expiry = (t0 + 1) + PSK_CYCLE_MS;
        assert!(now < expiry);
        // 到期前仍在冷却时，到期瞬间也应清空
        let _ = g.record_failure(dev, now + 10); // 第 31 次，不触发新冷却
        assert_eq!(g.failures_in_cycle(dev, now + 10), 31);
        assert_eq!(g.check(dev, expiry), Ok(()));
        assert_eq!(g.failures_in_cycle(dev, expiry), 0);
        // 新周期下一次失败重新从 1 开始并重新起算 24h 周期
        let fresh = g.record_failure(dev, expiry + 10);
        assert_eq!(fresh.failures_in_cycle, 1);
        assert_eq!(fresh.cooldown_triggered_ms, None);
        // 新周期 5 次失败：档位应从 60 秒重新开始
        let mut out = fresh;
        for _ in 0..4 {
            out = g.record_failure(dev, expiry + 20);
        }
        assert_eq!(out.failures_in_cycle, 5);
        assert_eq!(out.cooldown_triggered_ms, Some(60_000), "档位应已随旧周期清空");
        // 周期有效性边界：到期前 1ms 仍保留，到期即清零（另起一台设备验证）
        let dev_b = "dev-b";
        g.record_failure(dev_b, expiry + 10);
        assert_eq!(
            g.failures_in_cycle(dev_b, expiry + 10 + PSK_CYCLE_MS - 1),
            1
        );
        assert_eq!(g.failures_in_cycle(dev_b, expiry + 10 + PSK_CYCLE_MS), 0);
    }

    #[test]
    fn device_cooldown_cleared_immediately_when_cycle_expires() {
        let mut g = DevicePskGuard::new();
        let dev = "dev-x";
        let start = 1_000u64;
        let expiry = start + PSK_CYCLE_MS;
        // 先 4 次失败（不冷却），周期起点为 start
        for _ in 0..4 {
            g.record_failure(dev, start);
        }
        // 在周期到期前 30 秒触发第 5 次失败 → 60 秒冷却跨过周期到期点
        let fifth_at = expiry - 30_000;
        assert_eq!(g.record_failure(dev, fifth_at).cooldown_triggered_ms, Some(60_000));
        assert_eq!(g.check(dev, expiry - 1), Err(30_001));
        // 周期到期瞬间：立即清空剩余冷却、累计与档位
        assert_eq!(g.check(dev, expiry), Ok(()));
        assert_eq!(g.failures_in_cycle(dev, expiry), 0);
        let out = g.record_failure(dev, expiry);
        assert_eq!(out.failures_in_cycle, 1);
        assert_eq!(out.cooldown_triggered_ms, None);
    }

    #[test]
    fn device_psk_success_clears_all() {
        let mut g = DevicePskGuard::new();
        let dev = "dev-a";
        for _ in 0..5 {
            g.record_failure(dev, 10);
        }
        assert!(g.check(dev, 10).is_err());
        g.auth_success(dev);
        assert_eq!(g.check(dev, 10), Ok(()));
        for i in 1..=4 {
            let out = g.record_failure(dev, 20 + i);
            assert_eq!(out.failures_in_cycle, i as u32);
        }
        assert_eq!(g.record_failure(dev, 30).cooldown_triggered_ms, Some(60_000));
    }

    #[test]
    fn ip_new_connection_fixed_global_10s_window() {
        let mut g = IpConnGuard::new();
        let ip = "1.2.3.4";
        for i in 0..60 {
            assert_eq!(g.try_new_connection(ip, 0), Ok(()), "conn {i}");
            g.release_unauth(ip);
        }
        // 第 61 条在本窗口被拒，retry 到窗口边界并钳制到 5 秒
        assert_eq!(
            g.try_new_connection(ip, 0),
            Err(IpReject { retry_after_ms: 5_000 })
        );
        // 其他 IP 不受同窗口连坐
        assert_eq!(g.try_new_connection("5.6.7.8", 0), Ok(()));
        // 窗口尾接近边界：retry 至少 1 秒
        assert_eq!(
            g.try_new_connection(ip, 9_999),
            Err(IpReject { retry_after_ms: 1_000 })
        );
        // 全局窗口边界 10000ms 统一清零
        assert_eq!(g.try_new_connection(ip, 10_000), Ok(()));
        // 被拒绝的尝试不占计数：窗口内继续接受直到累计 60
        for i in 1..60 {
            assert_eq!(g.try_new_connection(ip, 10_000), Ok(()), "window2 conn {i}");
            g.release_unauth(ip);
        }
        assert!(g.try_new_connection(ip, 10_000).is_err());
    }

    #[test]
    fn ip_unauth_concurrent_limit_and_release() {
        let mut g = IpConnGuard::new();
        let ip = "10.0.0.1";
        for _ in 0..32 {
            assert_eq!(g.try_new_connection(ip, 100), Ok(()));
        }
        // 同时未认证 >32：超出拒绝
        assert!(g.try_new_connection(ip, 100).is_err());
        // 另一 IP 独立
        assert_eq!(g.try_new_connection("10.0.0.2", 100), Ok(()));
        // 一条认证成功后让出未认证名额，可再接一条
        g.release_unauth(ip);
        assert_eq!(g.try_new_connection(ip, 100), Ok(()));
        assert!(g.try_new_connection(ip, 100).is_err());
    }

    #[test]
    fn pop_invalid_consecutive_10_triggers_5s_cooldown_and_success_resets() {
        let mut g = IpConnGuard::new();
        let ip = "9.9.9.9";
        for i in 1..=9 {
            let out = g.on_pop_invalid(ip, 100);
            assert_eq!(out.consecutive, i);
            assert!(!out.cooldown_triggered);
        }
        // 成功一次清零连续计数
        g.on_pop_success(ip);
        for i in 1..=9 {
            let out = g.on_pop_invalid(ip, 200);
            assert_eq!(out.consecutive, i);
            assert!(!out.cooldown_triggered);
        }
        assert_eq!(g.try_new_connection(ip, 200), Ok(()), "未满 10 次不冷却");
        g.release_unauth(ip);
        let out = g.on_pop_invalid(ip, 300);
        assert_eq!(
            out,
            PopInvalidOutcome {
                consecutive: 0,
                cooldown_triggered: true
            }
        );
        // 触发 5 秒连接层冷却：期间新连接返回 connection_rate_limited
        assert_eq!(
            g.try_new_connection(ip, 300),
            Err(IpReject { retry_after_ms: 5_000 })
        );
        assert_eq!(
            g.try_new_connection(ip, 5_299),
            Err(IpReject { retry_after_ms: 1 })
        );
        // 其他 IP 不受影响；已认证连接不由本模块中断（无连接状态可断）
        assert_eq!(g.try_new_connection("8.8.8.8", 300), Ok(()));
        // 冷却结束：计数清零、恢复放行
        assert_eq!(g.try_new_connection(ip, 5_300), Ok(()));
        g.release_unauth(ip);
        // 再连续 9 次不触发
        for _ in 0..9 {
            assert!(!g.on_pop_invalid(ip, 6_000).cooldown_triggered);
        }
        assert_eq!(
            g.try_new_connection(ip, 6_000),
            Ok(()),
            "第一次触发后计数已清零，再 9 次不触发"
        );
    }
}
