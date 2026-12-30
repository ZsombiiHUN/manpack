// SPDX-License-Identifier: MPL-2.0
use manpack_proto::ClientMessage;
use std::time::{Duration, Instant};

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

    fn refill(&mut self) {
        let now = Instant::now();
        self.tokens = (self.tokens + (now - self.last).as_secs_f64() * self.rate).min(self.burst);
        self.last = now;
    }

    pub fn has(&mut self, cost: f64) -> bool {
        self.refill();
        self.tokens >= cost
    }

    pub fn is_full(&mut self) -> bool {
        self.has(self.burst)
    }

    pub fn take(&mut self, cost: f64) -> bool {
        let enough = self.has(cost);
        if enough {
            self.tokens -= cost;
        }
        enough
    }

    /// Takes in any case, and waits until that is paid for.
    pub async fn spend(&mut self, cost: f64) {
        self.refill();
        self.tokens -= cost;
        if self.tokens < 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(-self.tokens / self.rate)).await;
        }
    }
}

/// What one client's messages may cost everybody else. Whoever sends more is not thrown out but read more slowly, and
/// QUIC then holds them back at the source.
pub struct Rations {
    messages: Bucket,
    /// Messages that go to others
    passed_on: Bucket,
    bytes: Bucket,
    /// Going from channel to channel: everybody in both makes new keys
    moves: Bucket,
    /// Messages with voice secrets
    secrets: Bucket,
    /// Changes to the server, and long lists
    management: Bucket,
    /// What they last said about being away: whoever comes and goes changes channels
    away: bool,
}

impl Default for Rations {
    fn default() -> Self {
        Self {
            messages: Bucket::new(200.0, 600.0),
            passed_on: Bucket::new(30.0, 100.0),
            bytes: Bucket::new(32_768.0, 131_072.0),
            moves: Bucket::new(1.0, 10.0),
            secrets: Bucket::new(10.0, 60.0),
            management: Bucket::new(3.0, 30.0),
            away: false,
        }
    }
}

impl Rations {
    /// Waits until the client may have this.
    pub async fn wait_for(&mut self, message: Option<&ClientMessage>) {
        self.messages.spend(1.0).await;
        let Some(message) = message else { return };
        let size = match message {
            ClientMessage::JoinChannel { .. } | ClientMessage::CreateChannel { .. } => {
                return self.moves.spend(1.0).await;
            }
            ClientMessage::ShareSecret { .. } | ClientMessage::SetWhisper { .. } => {
                return self.secrets.spend(1.0).await;
            }
            ClientMessage::ListBans
            | ClientMessage::ListPeople
            | ClientMessage::Unban(_)
            | ClientMessage::Move { .. }
            | ClientMessage::EditChannel { .. }
            | ClientMessage::RemoveChannel(_)
            | ClientMessage::ShiftChannel { .. }
            | ClientMessage::EditServer { .. }
            | ClientMessage::EditRoles(_)
            | ClientMessage::SetRole { .. } => return self.management.spend(1.0).await,
            ClientMessage::SetStatus(status) if status.away != self.away => {
                self.away = status.away;
                return self.moves.spend(1.0).await;
            }
            ClientMessage::SetData { value, .. } => value.len(),
            ClientMessage::PluginMessage { data, .. } => data.len(),
            ClientMessage::SetStatus(_)
            | ClientMessage::Silence { .. }
            | ClientMessage::Kick { .. }
            | ClientMessage::Ban { .. }
            | ClientMessage::UseAdminKey(_) => 0,
            _ => return,
        };
        self.passed_on.spend(1.0).await;
        self.bytes.spend(size as f64).await;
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
        for n in 1..u64::from(LossMeter::HOLD) {
            assert!(meter.update(400 + n * 50, 4));
        }
        assert!(!meter.update(9999, 4));
    }

    #[test]
    fn bucket() {
        let mut bucket = Bucket::new(1.0, 3.0);
        assert_eq!((0..10).filter(|_| bucket.take(1.0)).count(), 3);
        assert!(!bucket.is_full());
    }

    #[tokio::test]
    async fn spending_too_much_takes_time() {
        let (mut bucket, start) = (Bucket::new(100.0, 10.0), Instant::now());
        for _ in 0..30 {
            bucket.spend(1.0).await;
        }
        assert!(start.elapsed() >= Duration::from_millis(190), "{:?}", start.elapsed());
    }
}
