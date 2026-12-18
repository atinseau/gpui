//! What the delete key of the software keyboard removes, which UIKit reports with
//! `deleteBackward`. This module uses no UIKit, so that its tests run on any platform.

use std::ops::Range;

/// What the delete key of the software keyboard does in the focused text input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BackwardDeletion {
    /// Removes the selected text.
    Selection(Range<usize>),
    /// Removes the composed character that ends at `caret`, in the text from `start`.
    PrecedingCharacter { start: usize, caret: usize },
    /// Goes to GPUI as a press of the backspace key, as from a hardware keyboard, because the
    /// text input has no text. A terminal is such an input: it reads keys rather than edits
    /// a document.
    Key,
    /// Does nothing, because the caret is at the start of the text that the input may edit.
    Nothing,
}

/// What the delete key does in a text input that may edit `document` and selects `selection`,
/// both in UTF-16 code units.
pub(crate) fn backward_deletion(
    document: Range<usize>,
    selection: Range<usize>,
) -> BackwardDeletion {
    if document.is_empty() {
        BackwardDeletion::Key
    } else if !selection.is_empty() {
        BackwardDeletion::Selection(selection)
    } else if selection.start <= document.start {
        BackwardDeletion::Nothing
    } else {
        BackwardDeletion::PrecedingCharacter {
            start: document.start,
            caret: selection.start,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletes_the_selection_or_the_preceding_character() {
        assert_eq!(
            backward_deletion(0..10, 2..5),
            BackwardDeletion::Selection(2..5)
        );
        assert_eq!(
            backward_deletion(3..10, 5..5),
            BackwardDeletion::PrecedingCharacter { start: 3, caret: 5 }
        );
        assert_eq!(backward_deletion(3..10, 3..3), BackwardDeletion::Nothing);
    }

    #[test]
    fn a_text_input_without_text_receives_the_key() {
        assert_eq!(backward_deletion(0..0, 0..0), BackwardDeletion::Key);
        assert_eq!(backward_deletion(4..4, 4..4), BackwardDeletion::Key);
    }
}
