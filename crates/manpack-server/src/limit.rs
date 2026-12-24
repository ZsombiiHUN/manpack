use std::time::Instant;

/// Token bucket: `rate` per second, up to `burst` at once.
pub struct Bucket {
    rate: f64,
    burst: f64,
    tokens: f64,
    last: Instant,
}

impl Bucket {
    pub fn new(rate: f64, burst: f64) -> Self {
        Self { rate, burst, tokens: burst, last: Instant::now() }
    }

    pub fn take(&mut self) -> bool {
        let now = Instant::now();
        self.tokens = (self.tokens + (now - self.last).as_secs_f64() * self.rate).min(self.burst);
        self.last = now;
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
}

/// Decides from QUIC's packet counts whether a connection loses packets.
#[derive(Default)]
pub struct LossMeter {
    sent: u64,
    lost: u64,
    /// Updates for which the connection still counts as lossy
    left: u32,
}

impl LossMeter {
    /// 30 seconds of updates
    const HOLD: u32 = 60;

    /// Takes the totals so far.
    pub fn update(&mut self, sent: u64, lost: u64) -> bool {
        let new_lost = lost.saturating_sub(self.lost);
        // One stray loss is no reason, unless little was sent
        if new_lost > 0 && new_lost * 100 >= sent.saturating_sub(self.sent) {
            self.left = Self::HOLD;
        } else {
            self.left = self.left.saturating_sub(1);
        }
        (self.sent, self.lost) = (sent, lost);
        self.left > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loss_meter() {
        let mut meter = LossMeter::default();
        assert!(!meter.update(100, 0));
        assert!(!meter.update(300, 1));
        assert!(meter.update(400, 4));
        for n in 1..LossMeter::HOLD as u64 {
            assert!(meter.update(400 + n * 50, 4));
        }
        assert!(!meter.update(9999, 4));
    }

    #[test]
    fn bucket() {
        let mut bucket = Bucket::new(1.0, 3.0);
        assert_eq!((0..10).filter(|_| bucket.take()).count(), 3);
    }
}
