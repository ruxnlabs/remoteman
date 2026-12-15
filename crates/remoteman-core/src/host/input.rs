//! Both transports enqueue through the same handler FIFO. Check that the
//! device still belongs to this session when its input reaches the handler.
use super::{Button, Call, ClickSink, CursorMsg, Event, Gate, HostHandler, Message};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};

pub(super) enum Delivery {
    Plain(Event),
    Motion(Event, u64, Arc<AtomicU64>),
    Click(Button, u64, Arc<ClickSink>),
}

pub(crate) struct Input {
    gate: Arc<Gate>,
    delivery: Delivery,
}

impl Input {
    pub(super) fn deliver(self, handler: &mut dyn HostHandler) {
        if !self.gate.live() || !self.gate.get().input {
            return;
        }
        match self.delivery {
            Delivery::Plain(event) => {
                let moved = matches!(event, Event::PointerTo { .. } | Event::PointerBy { .. });
                handler.input(event);
                if moved {
                    handler.pointer_moved();
                }
            }
            Delivery::Motion(event, id, progress) => {
                progress.store(u64::MAX, Ordering::SeqCst);
                handler.input(event);
                progress.store(id, Ordering::SeqCst);
                handler.pointer_moved();
            }
            Delivery::Click(button, click, sink) => {
                let epoch = sink.epoch.load(Ordering::Acquire) as u16;
                if let Some([x, y]) = handler.click(button) {
                    let motion = sink.motion.load(Ordering::SeqCst);
                    if motion < click
                        && (0.0..1.0).contains(&x)
                        && (0.0..1.0).contains(&y)
                        && let Some(tx) = sink.cursor.upgrade()
                    {
                        let _ = tx.send(CursorMsg::Message(Message::CursorClick { epoch, click, motion, x, y }));
                    }
                }
            }
        }
    }
}

pub(super) struct EndDevice<'a>(pub(super) &'a Gate);

impl Drop for EndDevice<'_> {
    fn drop(&mut self) {
        self.0.ended.store(true, Ordering::Release);
    }
}

impl Gate {
    fn live(&self) -> bool {
        !self.ended.load(Ordering::Acquire)
            && self.conn.close_reason().is_none()
            && self.lead.as_ref().is_none_or(|lead| lead.live())
    }

    pub(super) fn enqueue(self: &Arc<Self>, calls: &mpsc::Sender<Call>, delivery: Delivery) -> bool {
        calls.send(Call::Input(Input { gate: self.clone(), delivery })).is_ok()
    }
}
