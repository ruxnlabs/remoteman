use std::time::{Duration, Instant};

/// Poll positions independently of bitmap reads. Keep the last good picture
/// through a transient GDI failure and retry on the existing cursor poll.
#[derive(Default)]
pub(crate) struct ShapeCache {
    handle: Option<isize>,
    retry: Option<Instant>,
}

impl ShapeCache {
    pub(crate) fn read<T>(
        &mut self,
        handle: Option<isize>,
        now: Instant,
        read: impl FnOnce() -> Option<T>,
    ) -> Option<T> {
        if self.handle == handle && self.retry.is_none_or(|due| now < due) {
            return None;
        }
        self.handle = handle;
        self.retry = None;
        handle?;
        let image = read();
        if image.is_none() {
            self.retry = Some(now + Duration::from_millis(32));
        }
        image
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_bitmap_is_retried_without_movement_or_a_handle_change() {
        let mut cache = ShapeCache::default();
        let now = Instant::now();
        assert_eq!(cache.read(Some(1), now, || Some(11)), Some(11));
        assert_eq!(cache.read(Some(2), now, || None::<u8>), None);
        assert_eq!(
            cache.read(Some(2), now + Duration::from_millis(4), || panic!()),
            None::<u8>
        );
        let later = now + Duration::from_millis(32);
        assert_eq!(cache.read(Some(2), later, || Some(22)), Some(22));
        assert_eq!(
            cache.read(Some(2), later + Duration::from_secs(1), || panic!()),
            None::<u8>
        );
    }

    #[test]
    fn new_handle_and_redisplay_bypass_a_failed_read() {
        let mut cache = ShapeCache::default();
        let now = Instant::now();
        assert!(cache.read(Some(1), now, || None::<u8>).is_none());
        assert_eq!(cache.read(Some(2), now, || Some(22)), Some(22));
        assert!(cache.read(Some(3), now, || None::<u8>).is_none());
        assert_eq!(cache.read(None, now, || panic!()), None::<u8>);
        assert_eq!(
            cache.read(None, now + Duration::from_secs(1), || panic!()),
            None::<u8>
        );
        assert_eq!(
            cache.read(Some(3), now + Duration::from_secs(1), || Some(33)),
            Some(33)
        );
    }
}
