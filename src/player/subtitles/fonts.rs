//! Finds the fonts that subtitles ask for. `ass-tracer` gets only those,
//! because it keeps all it has in memory.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use ass_tracer::{Event, Script, Tag, TextItem, parse_text};
use fontdb::{Database, ID, Source};

/// What the player itself is written in. It is there on every computer.
const ROBOTO: &[u8] = include_bytes!("../../ui/fonts/Roboto.ttf");

/// Which fonts to take first for letters that the wanted one lacks. The first
/// ones look best beside Latin letters.
const FALLBACKS: [&str; 10] = [
    "Segoe UI",
    "Segoe UI Symbol",
    "Yu Gothic",
    "Meiryo",
    "Microsoft YaHei",
    "Microsoft JhengHei",
    "Malgun Gothic",
    "Nirmala UI",
    "Leelawadee UI",
    "Segoe UI Emoji",
];

/// All fonts of the computer.
fn system() -> &'static Database {
    static SYSTEM: OnceLock<Database> = OnceLock::new();
    SYSTEM.get_or_init(|| {
        let mut fonts = Database::new();
        fonts.load_system_fonts();
        fonts
    })
}

/// Family names and full names in lowercase, also the old kind of family, such
/// as "Segoe UI Semibold".
fn all_names() -> &'static HashMap<String, Vec<ID>> {
    static NAMES: OnceLock<HashMap<String, Vec<ID>>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut names: HashMap<String, Vec<ID>> = HashMap::new();
        for face in system().faces() {
            for name in names_of(system(), face.id) {
                names.entry(name).or_default().push(face.id);
            }
        }
        names
    })
}

fn names_of(fonts: &Database, id: ID) -> HashSet<String> {
    use ttf_parser::name_id;
    let read = |data: &[u8], index| {
        let Ok(face) = ttf_parser::Face::parse(data, index) else {
            return HashSet::new();
        };
        let is_name = |name: &ttf_parser::name::Name| {
            matches!(
                name.name_id,
                name_id::FAMILY
                    | name_id::FULL_NAME
                    | name_id::POST_SCRIPT_NAME
                    | name_id::TYPOGRAPHIC_FAMILY
            )
        };
        let names = face.names().into_iter().filter(is_name);
        names
            .filter_map(|name| name.to_string())
            .map(|name| name.to_lowercase())
            .collect()
    };
    fonts.with_face_data(id, read).unwrap_or_default()
}

fn has_letter(fonts: &Database, id: ID, letter: char) -> bool {
    let read = |data: &[u8], index| {
        let face = ttf_parser::Face::parse(data, index).ok();
        face.is_some_and(|face| face.glyph_index(letter).is_some())
    };
    fonts.with_face_data(id, read).unwrap_or(false)
}

/// The fonts for one track.
pub struct Fonts {
    /// The files so far.
    pub data: Vec<Arc<[u8]>>,
    /// Those that came with the subtitles, and Roboto.
    own: Database,
    own_names: HashSet<String>,
    /// Those from the computer.
    used: Vec<ID>,
    paths: HashSet<PathBuf>,
    names: HashSet<String>,
    letters: HashSet<char>,
    is_chinese: bool,
    is_korean: bool,
}

impl Fonts {
    pub fn new(language: Option<&str>) -> Fonts {
        let language = language.unwrap_or_default();
        let is = |names: [&str; 3]| names.iter().any(|name| language.starts_with(name));
        let mut fonts = Fonts {
            data: Vec::new(),
            own: Database::new(),
            own_names: HashSet::new(),
            used: Vec::new(),
            paths: HashSet::new(),
            names: HashSet::new(),
            letters: HashSet::new(),
            is_chinese: is(["zh", "chi", "zho"]),
            is_korean: is(["ko", "kor", "ko-"]),
        };
        fonts.add(ROBOTO.to_vec());
        fonts
    }

    /// Adds a font that came with the subtitles.
    pub fn add(&mut self, data: Vec<u8>) {
        let data: Arc<[u8]> = data.into();
        let shared: Arc<dyn AsRef<[u8]> + Sync + Send> = Arc::new(data.clone());
        for id in self.own.load_font_source(Source::Binary(shared)) {
            self.own_names.extend(names_of(&self.own, id));
        }
        self.data.push(data);
    }

    /// Finds what the styles of a script need.
    pub fn add_for_styles(&mut self, script: &Script) {
        for style in &script.styles {
            self.add_family(&style.font_name);
        }
    }

    /// Finds what the text of an event needs.
    pub fn add_for_event(&mut self, event: &Event) {
        for item in parse_text(&event.text) {
            match item {
                TextItem::Tag(Tag::FontName(Some(name))) => self.add_family(name),
                TextItem::Text(text) => text.chars().for_each(|letter| self.add_letter(letter)),
                _ => {}
            }
        }
    }

    fn add_family(&mut self, name: &str) {
        let name = name.trim_start_matches('@').to_lowercase();
        if self.own_names.contains(&name) || !self.names.insert(name.clone()) {
            return;
        }
        for &id in all_names().get(&name).into_iter().flatten() {
            self.take(id);
        }
    }

    fn add_letter(&mut self, letter: char) {
        // Roboto has these.
        if (' '..='~').contains(&letter)
            || letter.is_control()
            || is_invisible(letter)
            || !self.letters.insert(letter)
        {
            return;
        }
        let is_known = self
            .own
            .faces()
            .any(|face| has_letter(&self.own, face.id, letter))
            || self.used.iter().any(|&id| has_letter(system(), id, letter));
        if is_known {
            return;
        }
        let first = match (self.is_chinese, self.is_korean) {
            (true, _) => Some("Microsoft YaHei"),
            (_, true) => Some("Malgun Gothic"),
            _ => None,
        };
        let families = first.into_iter().chain(FALLBACKS);
        let ids = families.filter_map(|name| all_names().get(&name.to_lowercase()));
        let ids = ids.flatten().copied();
        let mut ids = ids.chain(system().faces().map(|face| face.id));
        if let Some(id) = ids.find(|&id| has_letter(system(), id, letter)) {
            self.take(id);
        }
    }

    /// Reads the file of a font of the computer.
    fn take(&mut self, id: ID) {
        let Some(face) = system().face(id) else {
            return;
        };
        self.used.push(id);
        let (Source::File(path) | Source::SharedFile(path, _)) = &face.source else {
            return;
        };
        if self.paths.insert(path.clone())
            && let Ok(data) = std::fs::read(path)
        {
            self.data.push(data.into());
        }
    }
}

/// Signs that only change what is around them.
fn is_invisible(letter: char) -> bool {
    matches!(letter, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_fonts_once() {
        let mut fonts = Fonts::new(None);
        assert_eq!(fonts.data.len(), 1);
        fonts.add_family("Roboto");
        fonts.add_family("No Font Has This Name");
        "Moonforge, naïve".chars().for_each(|c| fonts.add_letter(c));
        assert_eq!(fonts.data.len(), 1);
        // Which others there are depends on the computer.
        if let Some(face) = system().faces().next() {
            let name = &face.families[0].0;
            fonts.add_family(name);
            let count = fonts.data.len();
            assert!(count > 1, "{name}");
            fonts.add_family(&name.to_uppercase());
            assert_eq!(fonts.data.len(), count);
        }
    }
}
