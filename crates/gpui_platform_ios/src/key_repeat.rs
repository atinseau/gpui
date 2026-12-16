//! Which held key of a hardware keyboard repeats. UIKit sends a single press for a held key
//! and repeats only the text that it types itself, so the iOS backend repeats the keys whose
//! presses GPUI handles. This module uses no UIKit, so that its tests run on any platform.

/// The key that repeats, if any. Each key that starts repeating gets a new generation, which
/// its scheduled repetitions check, so those of an earlier key stop.
pub(crate) struct KeyRepeat<Key> {
    held: Option<(Key, u64)>,
    generation: u64,
}

impl<Key> Default for KeyRepeat<Key> {
    fn default() -> Self {
        Self {
            held: None,
            generation: 0,
        }
    }
}

impl<Key: PartialEq> KeyRepeat<Key> {
    /// Starts repeating a key whose press GPUI handled, in place of any other key, and returns
    /// the generation that its repetitions check.
    pub(crate) fn start(&mut self, key: Key) -> u64 {
        self.generation += 1;
        self.held = Some((key, self.generation));
        self.generation
    }

    /// Stops repeating a key when it goes up. Another key that goes up changes nothing.
    pub(crate) fn release(&mut self, key: &Key) {
        if self.held.as_ref().is_some_and(|(held, _)| held == key) {
            self.held = None;
        }
    }

    /// Stops repeating, as when GPUI does not handle a key or a modifier changes.
    pub(crate) fn stop(&mut self) {
        self.held = None;
    }

    /// Whether the key that started repeating with `generation` still repeats.
    pub(crate) fn repeats(&self, generation: u64) -> bool {
        self.held
            .as_ref()
            .is_some_and(|(_, held_generation)| *held_generation == generation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_repeats_until_it_goes_up() {
        let mut repeat = KeyRepeat::default();
        let down = repeat.start("down");
        assert!(repeat.repeats(down));

        repeat.release(&"up");
        assert!(repeat.repeats(down), "another key going up changes nothing");

        repeat.release(&"down");
        assert!(!repeat.repeats(down));
    }

    #[test]
    fn a_new_key_replaces_the_held_one() {
        let mut repeat = KeyRepeat::default();
        let down = repeat.start("down");
        let up = repeat.start("up");
        assert!(!repeat.repeats(down));
        assert!(repeat.repeats(up));

        // The first key going up does not stop the second.
        repeat.release(&"down");
        assert!(repeat.repeats(up));
    }

    #[test]
    fn pressing_the_same_key_again_restarts_its_repetition() {
        let mut repeat = KeyRepeat::default();
        let first = repeat.start("down");
        let second = repeat.start("down");
        assert!(!repeat.repeats(first));
        assert!(repeat.repeats(second));
    }

    #[test]
    fn stopping_ends_the_repetition() {
        let mut repeat = KeyRepeat::default();
        let down = repeat.start("down");
        repeat.stop();
        assert!(!repeat.repeats(down));
    }
}
