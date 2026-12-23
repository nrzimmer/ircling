//! Completes nicks and channels like zsh with `menu select`: the first Tab writes what all of them have in common and
//! shows them, and the next ones go through them.

use unicode_width::UnicodeWidthStr;

use crate::tui::widgets::prompt::Prompt;

const CHANNEL_PREFIXES: [char; 4] = ['#', '&', '+', '!'];

pub struct Completion {
    /// Where the word starts in the prompt, and where what we wrote ends
    start: usize,
    end: usize,
    word: String,
    pub names: Vec<String>,
    pub chosen: Option<usize>,
    /// What goes after the name
    suffix: &'static str,
}

fn is_same(a: char, b: char) -> bool {
    a == b || a.to_lowercase().eq(b.to_lowercase())
}

/// How many characters are the same in the start of both.
fn common(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(a, b)| is_same(*a, *b)).count()
}

/// The names that start with the word or, if there are none, the ones that have it.
fn find(word: &str, names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut names: Vec<String> = names.into_iter().collect();
    names.sort_by_key(|name| (name.to_lowercase(), name.clone()));
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    let length = word.chars().count();
    let lower = word.to_lowercase();
    if names.iter().any(|name| common(name, word) == length) {
        names.retain(|name| common(name, word) == length);
    } else {
        names.retain(|name| name.to_lowercase().contains(&lower));
    }
    names
}

impl Completion {
    /// Completes the word before the cursor, if there is something for it.
    ///
    /// `nick_suffix` is what goes after a nick at the start of the text.
    pub fn start(prompt: &mut Prompt, nicks: Vec<String>, channels: Vec<String>, nick_suffix: &'static str) -> Option<Self> {
        let before = prompt.before_cursor();
        let word: String = before.rsplit(char::is_whitespace).next().unwrap_or_default().to_string();
        let end = before.chars().count();
        let start = end - word.chars().count();
        if start == 0 && word.starts_with('/') {
            return None;
        }
        let is_channel = word.starts_with(CHANNEL_PREFIXES);
        let names = find(&word, if is_channel { channels } else { nicks });
        let suffix = if start == 0 && !is_channel { nick_suffix } else { " " };
        let mut completion = Self {
            start,
            end,
            word,
            names,
            chosen: None,
            suffix,
        };
        match completion.names.as_slice() {
            [] => None,
            [_] => {
                completion.choose(prompt, 0);
                Some(completion)
            }
            [first, others @ ..] => {
                let length = completion.word.chars().count();
                let shared = others.iter().map(|name| common(first, name)).min().unwrap_or(0);
                if shared > length && common(first, &completion.word) == length {
                    let more: String = first.chars().skip(length).take(shared - length).collect();
                    let text = format!("{}{more}", completion.word);
                    completion.write(prompt, &text);
                }
                Some(completion)
            }
        }
    }

    fn write(&mut self, prompt: &mut Prompt, text: &str) {
        prompt.replace(self.start..self.end, text);
        self.end = self.start + text.chars().count();
    }

    fn choose(&mut self, prompt: &mut Prompt, i: usize) {
        self.chosen = Some(i);
        // There may be a space already
        let suffix = if prompt.has_space_at(self.end) { self.suffix.trim_end() } else { self.suffix };
        let text = format!("{}{suffix}", self.names[i]);
        self.write(prompt, &text);
    }

    /// Whether there is something to choose. If not, more Tabs do nothing until another key.
    pub fn has_choices(&self) -> bool {
        self.names.len() > 1
    }

    /// Goes to the next name, or to the previous one, and around.
    pub fn go(&mut self, prompt: &mut Prompt, forward: bool) {
        if !self.has_choices() {
            return;
        }
        let count = self.names.len();
        let next = match (self.chosen, forward) {
            (Some(i), true) => (i + 1) % count,
            (None, true) => 0,
            (Some(i), false) => (i + count - 1) % count,
            (None, false) => count - 1,
        };
        self.choose(prompt, next);
    }

    /// Puts back what was typed.
    pub fn undo(mut self, prompt: &mut Prompt) {
        let word = std::mem::take(&mut self.word);
        self.write(prompt, &word);
    }
}

/// The names that fit in a row with the chosen one, as what goes before it, itself, and what goes after.
pub fn row(names: &[String], chosen: Option<usize>, width: usize) -> (String, String, String) {
    // In pages, so that they don't move at each step. Leaves room for the marks that there are more
    let room = width.saturating_sub(4);
    let (mut first, mut used) = (0, 0);
    let mut last = names.len();
    for (i, name) in names.iter().enumerate() {
        let columns = name.width() + 2;
        if used + columns > room && i > first {
            if chosen.unwrap_or(0) < i {
                last = i;
                break;
            }
            (first, used) = (i, 0);
        }
        used += columns;
    }
    let join = |names: &[String]| names.iter().map(|name| format!(" {name} ")).collect::<String>();
    let start = if first > 0 { "< " } else { " " };
    let end = if last < names.len() { " >" } else { "" };
    match chosen {
        Some(i) => (
            format!("{start}{}", join(&names[first..i])),
            format!(" {} ", names[i]),
            format!("{}{end}", join(&names[i + 1..last])),
        ),
        None => (format!("{start}{}{end}", join(&names[first..last])), String::new(), String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &str) -> Vec<String> {
        names.split_whitespace().map(String::from).collect()
    }

    fn start(prompt: &mut Prompt, text: &str) -> Option<Completion> {
        prompt.set_text(text);
        let nicks = names("zimmer Fulano fulgore FulX bob[away] Érico");
        Completion::start(prompt, nicks, names("#warpigs #WarCraft #rust"), ": ")
    }

    #[test]
    fn completes_when_there_is_one() {
        let mut prompt = Prompt::new(80, 24);
        for (text, expected) in [
            ("ZI", "zimmer: "),
            ("hi zi", "hi zimmer "),
            ("éri", "Érico: "),
            // In the middle, since none starts with it
            ("away", "bob[away]: "),
            ("/join #RU", "/join #rust "),
            ("#ru", "#rust "),
            ("/query bo", "/query bob[away] "),
            ("nobody", "nobody"),
            ("/zi", "/zi"),
        ] {
            let completion = start(&mut prompt, text);
            assert_eq!(prompt.text(), expected);
            // The next ones do nothing
            if let Some(mut completion) = completion {
                completion.go(&mut prompt, true);
                completion.go(&mut prompt, false);
                assert!(!completion.has_choices());
            }
            assert_eq!(prompt.text(), expected);
        }
        // With something after the cursor
        prompt.set_text("zi hello");
        prompt.go_to(2);
        Completion::start(&mut prompt, names("zimmer"), Vec::new(), ": ").unwrap();
        assert_eq!((prompt.text().as_str(), prompt.before_cursor().as_str()), ("zimmer: hello", "zimmer:"));
    }

    #[test]
    fn goes_around_when_there_are_more() {
        let mut prompt = Prompt::new(80, 24);
        let mut completion = start(&mut prompt, "f").unwrap();
        assert_eq!((completion.names.clone(), prompt.text().as_str()), (names("Fulano fulgore FulX"), "ful"));
        let mut go = |forward| {
            completion.go(&mut prompt, forward);
            prompt.text()
        };
        assert_eq!([go(true), go(true), go(true), go(true)], ["Fulano: ", "fulgore: ", "FulX: ", "Fulano: "]);
        assert_eq!([go(false), go(false)], ["FulX: ", "fulgore: "]);
        completion.undo(&mut prompt);
        assert_eq!(prompt.text(), "f");
        let mut completion = start(&mut prompt, "see #WAR").unwrap();
        completion.go(&mut prompt, false);
        assert_eq!(prompt.text(), "see #warpigs ");
        assert_eq!(start(&mut prompt, "").unwrap().names.len(), 6);
    }

    #[test]
    fn shows_the_chosen_one() {
        let all = names("aaaa bbbb cccc dddd eeee");
        let show = |chosen, width| {
            let (before, name, after) = row(&all, chosen, width);
            format!("{before}[{name}]{after}")
        };
        assert_eq!(show(None, 80), "  aaaa  bbbb  cccc  dddd  eeee []");
        assert_eq!(show(Some(1), 16), "  aaaa [ bbbb ] >");
        assert_eq!(show(Some(2), 16), "< [ cccc ] dddd  >");
        assert_eq!(show(Some(4), 16), "< [ eeee ]");
        assert_eq!(show(Some(4), 3), "< [ eeee ]");
    }
}
