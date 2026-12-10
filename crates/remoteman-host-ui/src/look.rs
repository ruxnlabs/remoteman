//! The window's look (theme, backdrop, accent), chosen on the About page and kept in a small file
//! in the app's own folder: `theme=dark`, `backdrop=subtle`, `accent=mauve`, a line each.

use std::path::Path;

use remoteman_ui::theme::{LOOK_ACCENTS, LOOK_BACKDROPS, LOOK_THEMES};
use remoteman_ui::{AccentColor, BackdropMode, ThemeFlavor};

/// The chosen theme, backdrop and accent, as indices into remoteman-ui's `LOOK_*` lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look(pub [usize; 3]);

const FILE: &str = "host-look";

impl Look {
    /// The look kept in `dir`; the first of each (same as the system, frosted glass, blue) where
    /// nothing is.
    pub fn load(dir: &Path) -> Look {
        Look::parse(&std::fs::read_to_string(dir.join(FILE)).unwrap_or_default())
    }

    pub fn save(self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join(FILE), self.text())
    }

    fn parse(text: &str) -> Look {
        let at = |key: &str, list: &[(&str, &str)]| {
            let value = text.lines().find_map(|l| l.split_once('=').filter(|(k, _)| k.trim() == key).map(|(_, v)| v.trim()));
            list.iter().position(|(k, _)| Some(*k) == value).unwrap_or(0)
        };
        Look([at("theme", &LOOK_THEMES), at("backdrop", &LOOK_BACKDROPS), at("accent", &LOOK_ACCENTS)])
    }

    fn text(self) -> String {
        let [t, b, a] = self.0;
        format!("theme={}\nbackdrop={}\naccent={}\n", LOOK_THEMES[t.min(2)].0, LOOK_BACKDROPS[b.min(2)].0, LOOK_ACCENTS[a.min(2)].0)
    }

    /// The same look with one part (0 theme, 1 backdrop, 2 accent) changed.
    pub fn with(self, which: usize, choice: usize) -> Look {
        let mut look = self.0;
        if let Some(part) = look.get_mut(which) {
            *part = choice.min(2);
        }
        Look(look)
    }
}

/// The theme's values for a look.
pub fn look_of(look: Look) -> (ThemeFlavor, BackdropMode, AccentColor) {
    let [t, b, a] = look.0;
    remoteman_ui::theme::look_of(LOOK_THEMES[t.min(2)].0, LOOK_BACKDROPS[b.min(2)].0, LOOK_ACCENTS[a.min(2)].0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_and_read_back() {
        let look = Look([2, 1, 1]);
        assert_eq!(Look::parse(&look.text()), look);
        assert_eq!(Look::parse(""), Look([0, 0, 0]));
        assert_eq!(Look::parse("theme=nope\naccent=lavender"), Look([0, 0, 2]));
        assert_eq!(look.with(0, 7), Look([2, 1, 1]).with(0, 2));
    }
}
