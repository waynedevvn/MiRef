//! Render requests coalesce, but accepted incremental updates are never discarded
//! within the same `binding_gen`. A `rebind` or `suspend` advances `binding_gen`
//! monotonically and drops any queued packets from older generations.
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
use std::time::Duration;
use crate::protocol::{Error, MAX_PACKET};

pub const MAX_PENDING_BYTES: usize = 64 * 1024 * 1024;
const MAX_PENDING_FRAMES: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub binding_gen: u64,
    pub bytes: Vec<u8>,
}

#[derive(Default)]
struct Pending {
    binding_gen: u64,
    suspended: bool,
    packets: VecDeque<Packet>,
    bytes: usize,
    closed: bool,
    wake: bool,
}

#[derive(Default)]
pub struct Mailbox {
    pending: Mutex<Pending>,
    ready: Condvar,
}

pub enum Receive {
    Packets(Vec<Packet>),
    Wake,
    Closed,
}

impl Mailbox {
    pub fn binding_gen(&self) -> u64 {
        self.pending.lock().unwrap().binding_gen
    }

    pub fn is_suspended(&self) -> bool {
        self.pending.lock().unwrap().suspended
    }

    /// Enqueues `packet` at the mailbox's current `binding_gen` (dropped silently while suspended).
    pub fn send(&self, packet: Vec<u8>) -> Result<(), Error> {
        if packet.len() > MAX_PACKET { return Err(Error("Canvas packet is too large")); }
        let mut pending = self.pending.lock().unwrap();
        if pending.closed { return Err(Error("Canvas renderer is stopped")); }
        if pending.suspended { return Ok(()); }
        if pending.bytes + packet.len() > MAX_PENDING_BYTES || pending.packets.len() >= MAX_PENDING_FRAMES {
            return Err(Error("Canvas mailbox is full; update was not accepted"));
        }
        let binding_gen = pending.binding_gen;
        pending.bytes += packet.len();
        pending.packets.push_back(Packet { binding_gen, bytes: packet });
        self.ready.notify_one();
        Ok(())
    }

    /// Enqueues `packet` only when `binding_gen` matches the active generation and the mailbox is
    /// not suspended. Stale packets are discarded and return `Ok(false)`.
    pub fn send_for(&self, binding_gen: u64, packet: Vec<u8>) -> Result<bool, Error> {
        if packet.len() > MAX_PACKET { return Err(Error("Canvas packet is too large")); }
        let mut pending = self.pending.lock().unwrap();
        if pending.closed { return Err(Error("Canvas renderer is stopped")); }
        if pending.suspended || pending.binding_gen != binding_gen { return Ok(false); }
        if pending.bytes + packet.len() > MAX_PENDING_BYTES || pending.packets.len() >= MAX_PENDING_FRAMES {
            return Err(Error("Canvas mailbox is full; update was not accepted"));
        }
        pending.bytes += packet.len();
        pending.packets.push_back(Packet { binding_gen, bytes: packet });
        self.ready.notify_one();
        Ok(true)
    }

    /// Advances `binding_gen` monotonically, resumes delivery, clears queued packets from older
    /// generations, and wakes the render thread. Returns the effective `binding_gen`.
    pub fn rebind(&self, binding_gen: u64) -> u64 {
        self.advance(binding_gen, false, None)
    }

    /// Rebinds and enqueues `frame` as the first packet of the new generation in the same wakeup.
    /// A host switching boards must use this: waking the render thread on its own would let it draw
    /// one empty scene (a transparent hole on macOS, a black frame on opaque swapchains) before the
    /// incoming board's first full frame arrives. An oversized frame is rejected without rebinding,
    /// so either both take effect or neither does.
    pub fn rebind_with(&self, binding_gen: u64, frame: Vec<u8>) -> Result<u64, Error> {
        if frame.len() > MAX_PACKET { return Err(Error("Canvas packet is too large")); }
        Ok(self.advance(binding_gen, false, Some(frame)))
    }

    /// Advances `binding_gen` monotonically, suspends frame delivery, clears queued packets,
    /// and wakes the render thread. Returns the effective `binding_gen`.
    pub fn suspend(&self, binding_gen: u64) -> u64 {
        self.advance(binding_gen, true, None)
    }

    /// The single place that moves `binding_gen`: stale packets are dropped before the first packet
    /// of the new generation is queued, so the render thread never sees an empty new generation first.
    fn advance(&self, binding_gen: u64, suspended: bool, frame: Option<Vec<u8>>) -> u64 {
        let mut pending = self.pending.lock().unwrap();
        let next = binding_gen.max(pending.binding_gen.saturating_add(1));
        pending.binding_gen = next;
        pending.suspended = suspended;
        pending.packets.clear();
        pending.bytes = 0;
        if let Some(bytes) = frame {
            pending.bytes = bytes.len();
            pending.packets.push_back(Packet { binding_gen: next, bytes });
        }
        pending.wake = true;
        self.ready.notify_one();
        next
    }

    pub fn wake(&self) {
        self.pending.lock().unwrap().wake = true;
        self.ready.notify_one();
    }

    pub fn close(&self) {
        self.pending.lock().unwrap().closed = true;
        self.ready.notify_one();
    }

    pub fn receive(&self, timeout: Option<Duration>) -> Receive {
        let mut p = self.pending.lock().unwrap();
        if p.packets.is_empty() && !p.closed && !p.wake {
            p = if let Some(timeout) = timeout { self.ready.wait_timeout(p, timeout).unwrap().0 }
                else { self.ready.wait_while(p, |p| p.packets.is_empty() && !p.closed && !p.wake).unwrap() };
        }
        if p.closed { p.packets.clear(); p.bytes = 0; return Receive::Closed; }
        p.wake = false;
        if p.packets.is_empty() { return Receive::Wake; }
        p.bytes = 0;
        Receive::Packets(p.packets.drain(..).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalescing_preserves_incremental_updates_in_order() {
        let mailbox = Mailbox::default();
        mailbox.send(vec![1]).unwrap(); mailbox.send(vec![2]).unwrap();
        let Receive::Packets(packets) = mailbox.receive(None) else { panic!() };
        assert_eq!(
            packets,
            vec![
                Packet { binding_gen: 0, bytes: vec![1] },
                Packet { binding_gen: 0, bytes: vec![2] },
            ]
        );
        mailbox.close();
        assert!(mailbox.send(vec![3]).is_err());
        assert!(matches!(mailbox.receive(None), Receive::Closed));
    }

    #[test]
    fn bounded_mailbox_rejects_instead_of_losing_state() {
        let mailbox = Mailbox::default();
        for _ in 0..MAX_PENDING_FRAMES { mailbox.send(vec![1]).unwrap(); }
        assert!(mailbox.send(vec![2]).is_err());
        let Receive::Packets(packets) = mailbox.receive(None) else { panic!() };
        assert_eq!(packets.len(), MAX_PENDING_FRAMES);
    }

    #[test]
    fn rebind_and_suspend_drop_stale_frames_and_enforce_monotonic_gen() {
        let mailbox = Mailbox::default();
        assert_eq!(mailbox.binding_gen(), 0);
        mailbox.send(vec![10]).unwrap();

        // Rebind to gen 1 clears queued gen 0 packet and wakes.
        assert_eq!(mailbox.rebind(1), 1);
        assert_eq!(mailbox.binding_gen(), 1);
        assert!(!mailbox.is_suspended());
        assert!(matches!(mailbox.receive(Some(Duration::ZERO)), Receive::Wake));

        // Stale gen 0 packet is silently discarded; current gen 1 is accepted.
        assert!(!mailbox.send_for(0, vec![11]).unwrap());
        assert!(mailbox.send_for(1, vec![12]).unwrap());

        // Non-increasing rebind(1) still advances monotonically to gen 2 and drops gen 1 queue.
        assert_eq!(mailbox.rebind(1), 2);
        assert_eq!(mailbox.binding_gen(), 2);
        assert!(!mailbox.send_for(1, vec![13]).unwrap());
        assert!(mailbox.send_for(2, vec![14]).unwrap());
        let Receive::Packets(packets) = mailbox.receive(None) else { panic!() };
        assert_eq!(packets, vec![Packet { binding_gen: 2, bytes: vec![14] }]);

        // Suspend advances monotonically, clears queued packets, drops frames while suspended,
        // and still allows wake() for independent exports.
        mailbox.send_for(2, vec![15]).unwrap();
        assert_eq!(mailbox.suspend(2), 3);
        assert_eq!(mailbox.binding_gen(), 3);
        assert!(mailbox.is_suspended());
        assert!(matches!(mailbox.receive(Some(Duration::ZERO)), Receive::Wake));
        assert!(!mailbox.send_for(3, vec![16]).unwrap());
        mailbox.send(vec![17]).unwrap();
        mailbox.wake();
        assert!(matches!(mailbox.receive(Some(Duration::ZERO)), Receive::Wake));

        // Rebind resumes frame acceptance at a fresh generation.
        assert_eq!(mailbox.rebind(5), 5);
        assert!(!mailbox.is_suspended());
        assert!(mailbox.send_for(5, vec![18]).unwrap());
        let Receive::Packets(packets) = mailbox.receive(None) else { panic!() };
        assert_eq!(packets, vec![Packet { binding_gen: 5, bytes: vec![18] }]);
    }

    #[test]
    fn rebind_with_delivers_the_first_frame_in_the_same_wakeup() {
        let mailbox = Mailbox::default();
        mailbox.send(vec![10]).unwrap();

        // The rebind and the incoming board's first full frame land in one wakeup: the render thread
        // never draws an empty scene between tabs, and the old generation's frame is gone.
        let generation = mailbox.rebind_with(1, vec![0x42]).unwrap();
        assert_eq!(generation, 1);
        assert_eq!(mailbox.binding_gen(), 1);
        let Receive::Packets(packets) = mailbox.receive(Some(Duration::ZERO)) else { panic!() };
        assert_eq!(packets, vec![Packet { binding_gen: 1, bytes: vec![0x42] }]);
        assert!(matches!(mailbox.receive(Some(Duration::ZERO)), Receive::Wake));

        // Only the frame of the generation the caller asked for is accepted afterwards.
        assert!(!mailbox.send_for(0, vec![11]).unwrap());
        assert!(mailbox.send_for(1, vec![12]).unwrap());

        // An oversized initial frame must not commit the rebind: nothing is half applied.
        assert!(mailbox.rebind_with(9, vec![0; MAX_PACKET + 1]).is_err());
        assert_eq!(mailbox.binding_gen(), 1);
        assert!(!mailbox.is_suspended());
        let Receive::Packets(packets) = mailbox.receive(Some(Duration::ZERO)) else { panic!() };
        assert_eq!(packets, vec![Packet { binding_gen: 1, bytes: vec![12] }]);

        // A rebind with a frame still resumes after suspend and advances monotonically.
        mailbox.suspend(1);
        assert_eq!(mailbox.rebind_with(0, vec![0x43]).unwrap(), 3);
        assert!(!mailbox.is_suspended());
        let Receive::Packets(packets) = mailbox.receive(Some(Duration::ZERO)) else { panic!() };
        assert_eq!(packets, vec![Packet { binding_gen: 3, bytes: vec![0x43] }]);
    }
}
