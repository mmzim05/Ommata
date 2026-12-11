//! The folder being browsed, as plain data: no window, no drawing. Its rules
//! (what the filter lets through, where a step lands, which files are the
//! neighbours) are unit-tested below.

use super::*;

/// The files of a folder, the position in them, and each file's sidecar data.
pub(super) struct Folder {
    /// Every file in the folder; `files` is the part the filter lets through.
    pub(super) listing: Vec<PathBuf>,
    /// The files the filter lets through, in order.
    pub(super) files: Vec<PathBuf>,
    /// The shown file's position in `files`.
    pub(super) index: usize,
    /// Direction of the last step through the folder (1 or -1): trashing a
    /// file moves on the same way.
    pub(super) last_step: isize,
    /// Tags, rating and label per file, from the sidecars.
    pub(super) meta: HashMap<PathBuf, Meta>,
    /// Files tagged this session: a folder scan still running must not
    /// overwrite them with what their sidecar said before.
    pub(super) meta_written: std::collections::HashSet<PathBuf>,
    pub(super) filter: Filter,
}

impl Default for Folder {
    fn default() -> Self {
        Self {
            listing: Vec::new(),
            files: Vec::new(),
            index: 0,
            last_step: 1,
            meta: HashMap::new(),
            meta_written: Default::default(),
            filter: Filter::default(),
        }
    }
}

impl Folder {
    /// The shown file.
    pub(super) fn current(&self) -> Option<&PathBuf> {
        self.files.get(self.index)
    }

    /// `path`'s sidecar data, empty when it has none.
    pub(super) fn meta_of(&self, path: &Path) -> Meta {
        self.meta.get(path).cloned().unwrap_or_default()
    }

    /// The files the filter lets through and where `keep` (or the shown file)
    /// lands among them.
    pub(super) fn narrowed(&self, keep: Option<PathBuf>) -> (Vec<PathBuf>, usize) {
        let keep = keep.or_else(|| self.current().cloned());
        tags::narrow(&self.listing, keep.as_deref(), &self.filter, |path| {
            self.meta_of(path)
        })
    }

    /// Where a step of `delta` files from the shown one lands, wrapping round
    /// the ends. None with fewer than two files. Remembers the direction.
    pub(super) fn step_target(&mut self, delta: isize) -> Option<usize> {
        self.last_step = delta.signum();
        let count = self.files.len() as isize;
        (count > 1).then(|| (self.index as isize + delta).rem_euclid(count) as usize)
    }

    /// The previous, shown and next files, which are loaded ahead of use.
    pub(super) fn neighbourhood(&self) -> Vec<PathBuf> {
        let count = self.files.len();
        [count - 1, 0, 1]
            .iter()
            .map(|offset| self.files[(self.index + offset) % count].clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(names: &[&str], index: usize) -> Folder {
        let files: Vec<PathBuf> = names.iter().map(PathBuf::from).collect();
        Folder {
            listing: files.clone(),
            files,
            index,
            ..Folder::default()
        }
    }

    #[test]
    fn steps_wrap_round_both_ends() {
        let mut folder = folder(&["a", "b", "c"], 2);
        assert_eq!(folder.step_target(1), Some(0));
        assert_eq!(folder.step_target(-1), Some(1));
        folder.index = 0;
        assert_eq!(folder.step_target(-1), Some(2));
        assert_eq!(folder.last_step, -1);
    }

    #[test]
    fn one_file_has_nowhere_to_step() {
        let mut folder = folder(&["a"], 0);
        assert_eq!(folder.step_target(1), None);
        assert_eq!(Folder::default().step_target(1), None);
    }

    #[test]
    fn neighbours_are_previous_current_next() {
        let folder = folder(&["a", "b", "c"], 0);
        let names: Vec<_> = folder
            .neighbourhood()
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["c", "a", "b"]);
    }

    #[test]
    fn an_inactive_filter_keeps_every_file_and_the_shown_one() {
        let folder = folder(&["a", "b", "c"], 1);
        let (files, index) = folder.narrowed(None);
        assert_eq!(files.len(), 3);
        assert_eq!(index, 1);
    }

    #[test]
    fn a_file_with_no_sidecar_has_empty_meta() {
        let folder = folder(&["a"], 0);
        assert_eq!(folder.meta_of(Path::new("a")), Meta::default());
    }
}
