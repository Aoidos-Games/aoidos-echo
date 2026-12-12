//! Sidecar 重试调度策略；由播放器和 CLI 在各自会话边界执行。

use std::thread;
use std::time::Duration;

/// 单次重试等待结束时的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryWait {
    /// 等待结束，可以启动下一次尝试。
    Ready,
    /// 等待期间收到取消请求。
    Cancelled,
    /// 重试次数已达到策略上限。
    Exhausted,
}

/// 有界指数退避策略，重试序号从 1 开始，首轮失败不计作重试。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    initial_delay: Duration,
    max_delay: Duration,
    max_retries: u32,
}

impl RetryPolicy {
    /// 创建指数退避策略。首个等待时长和后续等待均限制在 `max_delay` 以内。
    #[must_use]
    pub const fn new(initial_delay: Duration, max_delay: Duration, max_retries: u32) -> Self {
        Self {
            initial_delay,
            max_delay,
            max_retries,
        }
    }

    /// 返回给定 1-based 重试序号的等待时长；超过上限或序号为零时返回 `None`。
    #[must_use]
    pub fn delay_before_retry(&self, retry_number: u32) -> Option<Duration> {
        if retry_number == 0 || retry_number > self.max_retries {
            return None;
        }
        let multiplier = 1_u32.checked_shl(retry_number - 1);
        let delay = multiplier
            .and_then(|factor| self.initial_delay.checked_mul(factor))
            .unwrap_or(self.max_delay)
            .min(self.max_delay);
        Some(delay)
    }

    /// 等待给定重试机会，并以最多 10ms 的间隔检查取消状态。
    pub fn wait_before_retry(
        &self,
        retry_number: u32,
        mut is_cancelled: impl FnMut() -> bool,
    ) -> RetryWait {
        let Some(delay) = self.delay_before_retry(retry_number) else {
            return RetryWait::Exhausted;
        };

        let started = std::time::Instant::now();
        loop {
            if is_cancelled() {
                return RetryWait::Cancelled;
            }
            let remaining = delay.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return RetryWait::Ready;
            }
            thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    }

    #[must_use]
    pub const fn max_retries(&self) -> u32 {
        self.max_retries
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self::new(Duration::from_millis(100), Duration::from_secs(2), 3)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::{RetryPolicy, RetryWait};

    #[test]
    fn exponential_delay_is_capped_and_retries_are_bounded() {
        let policy = RetryPolicy::new(Duration::from_millis(100), Duration::from_millis(350), 4);
        assert_eq!(policy.delay_before_retry(0), None);
        assert_eq!(
            policy.delay_before_retry(1),
            Some(Duration::from_millis(100))
        );
        assert_eq!(
            policy.delay_before_retry(2),
            Some(Duration::from_millis(200))
        );
        assert_eq!(
            policy.delay_before_retry(3),
            Some(Duration::from_millis(350))
        );
        assert_eq!(
            policy.delay_before_retry(4),
            Some(Duration::from_millis(350))
        );
        assert_eq!(policy.delay_before_retry(5), None);
        assert_eq!(policy.max_retries(), 4);
    }

    #[test]
    fn retry_wait_returns_exhausted_without_sleeping_past_limit() {
        let policy = RetryPolicy::new(Duration::ZERO, Duration::ZERO, 1);
        assert_eq!(policy.wait_before_retry(2, || false), RetryWait::Exhausted);
        assert_eq!(policy.wait_before_retry(1, || false), RetryWait::Ready);
    }

    #[test]
    fn cancellation_during_retry_wait_is_observed_promptly() {
        let policy = RetryPolicy::new(Duration::from_secs(1), Duration::from_secs(1), 1);
        let checks = AtomicUsize::new(0);
        let result = policy.wait_before_retry(1, || checks.fetch_add(1, Ordering::Relaxed) >= 2);
        assert_eq!(result, RetryWait::Cancelled);
        assert!(checks.load(Ordering::Relaxed) >= 3);
    }
}
