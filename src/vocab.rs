// Personal vocabulary learning for VoxChat.
//
// Two sources feed one short hint (initial prompt) for whisper:
//   1. ~/.config/voxchat/vocab.txt      - your words (seeded, hand-editable)
//   2. ~/.local/state/voxchat/vocab-learned.tsv - words learned automatically
//      (from text you type in Freebuff Desktop, and from fixes you make after
//      a dictation lands).
//
// The hint is rebuilt on each dictation, de-duplicated, and capped so whisper
// stays fast. Nothing here touches the network.
use crate::config::Config;
use crate::util;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// Seeded words for Nick's world. One word or short phrase per line.
pub const SEED: &str = "\
# VoxChat vocabulary - words whisper should know.
# One word or short phrase per line. Lines starting with # are comments.
# Seeded on install; add your own words here or run: voxchat vocab add WORD
Bindles
Nick
VoxChat
Omarchy
Arch
Linux
Hyprland
Wayland
Freebuff
Freebuff Desktop
FreeCode
FreeCode Desktop
Buffy
BuffDeck
ProjMap
Alienware
Legion
Asus
piper
whisper
whisper.cpp
whisper-server
Whisper Flow
Rust
Tauri
Quickshell
Electron
Vulkan
PipeWire
PulseAudio
Silero
wtype
wl-copy
wl-paste
paplay
pw-record
pw-play
IndexedDB
glslc
shaderc
ggml
GitHub
";

/// Very common English words that are never useful as vocabulary hints.
const STOP: &str = "\
a about above after again against all also am an and any are as at be because been before being
below between both but by can cannot could did do does doing down during each few for from further
had has have having he her here hers herself him himself his how i if in into is it its itself just
me more most my myself no nor not now of off on once only or other our ours ourselves out over own
same she should so some such than that the their theirs them themselves then there these they this
those through to too under until up very was we were what when where which while who whom why will
with would you your yours yourself yourselves
add after all also always another any anything around ask asked away back bad because been before
best better big both call called came can cant come could day days did different does done dont
down each easy else end enough even ever every everything example far feel few find first fix fixed
get gets getting give given go going gone good got great hand hard hasnt have havent help her here
high him his how however into its just keep kept kind know known last later least less let lets
like likely line list little long look looked lot made make makes making many may maybe mean might
mind more most much must need needed needs never new next nice none nothing now number off often
old once one ones only open order other others our out over own part per place please put question
quite rather really right run said same say says see seem set several shall show side since small
some something soon still such sure take taken tell than thank thanks that thats the their them
then there these they thing things think this those though thought three through time times today
told too took try two under until upon use used using very want wanted was way ways well went were
what when where whether which while who whole why will with without word words work worked working
works would write writing wrote yeah year years yes yet you your youre
able actually almost alone already also although among amount another answer anything apply aren
arent around available away awesome bad basically become becomes been before begin behind being
believe best better bit both brief briefly bring build built call called came cant care case
certain certainly change changed check checked clear clearly close code come comes coming common
complete completely cool could couldnt course current currently cut data date day days deal
decide default did didnt different difficult direct do does doesnt doing done dont double down
during each early easy either else end ended enough ensure entire error errors even ever every
everyone everything exactly example examples except expect far fast feel few file files fill final
find fine first fix fixed follow following for form found from front full fully further get gets
give given go goes going gone good got grab great group hand handle happens hard has hasnt have
havent having help her here high him his hold how however idea if ignore important include
included info instead into issue issues it item items its itself just keep kept key kind knew
know known large last late later least leave left less let lets level like likely line list
little live local long look looked looking looks lot low made main make makes making manage many
may maybe mean means meant message messages mind minute miss more most much must name named
need needed needs never new next nice night no none normal not note noted nothing notice now
number of off often ok okay old on once one ones only open option options or order other others
our out over own page part particular pass past people per perhaps person pick place plan please
point points possible post pretty probably problem problems probably provide put question quick
quickly quite random rather read ready real really reason recent recently recommend remember
remove reply replies report request require result results return right run running said same
save saw say says second see seem seen send sent set several shall share short should show side
simple simply since single site small so some someone something sometimes soon sort sound start
started still stop stuff such sure switch system take taken talk tell tells text than thank thanks
that thats the their them then there these they thing things think this those though thought
three through time times tip tips today todo told too took tool tools top try trying turn two type
under understand until up update use used useful user uses using usually valid value verify very
via want wanted wants was watch way ways well went were what when where whether which while who
whole why will wish with within without word words work worked working works would write writing
written wrong yeah year years yes yet you your youre
account accounts agent agents arch attempt attempts checks check clean compiles compute computer
computers continue continued desktop desktops edit edits elegant experience featured features finish
finished focus forth green hole install installs literally notch polish polished powered prefer project
projects prompt prompts provider providers publish reboot release releases remaining restart roadmap screen
screens sessions suites task tasks tests throw tree unify unified urgent version versions wiring workflow
workbench client clients server servers desktop latest current working building updating upgrade upgraded
";

const MAX_STORED: usize = 400;
const MAX_SEEN: usize = 1000;

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn seed_path() -> std::path::PathBuf {
    util::config_dir().join("vocab.txt")
}

pub fn learned_path() -> std::path::PathBuf {
    util::state_dir().join("vocab-learned.tsv")
}

fn seen_path() -> std::path::PathBuf {
    util::state_dir().join("vocab-seen.txt")
}

/// Write the built-in seed vocabulary file if it is missing (or reset it).
pub fn init_seed(reset: bool) -> std::path::PathBuf {
    let p = seed_path();
    util::ensure_dir(&util::config_dir());
    if reset || !p.exists() {
        let _ = fs::write(&p, SEED);
    }
    p
}

/// Words from the user's vocabulary file, in file order, without comments.
pub fn seed_words() -> Vec<String> {
    let path = seed_path();
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(_) => SEED.to_string(),
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // One entry per line; allow several comma-separated words on one line.
        for part in line.split(',') {
            let w = part.trim();
            if !w.is_empty() {
                out.push(w.to_string());
            }
        }
    }
    out
}

#[derive(Clone, Debug)]
struct Entry {
    word: String,
    count: u32,
    last: u64,
}

fn load_learned() -> Vec<Entry> {
    let mut out = Vec::new();
    let Ok(text) = fs::read_to_string(learned_path()) else {
        return out;
    };
    for line in text.lines() {
        let mut it = line.splitn(3, '\t');
        let (Some(c), Some(t), Some(w)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        let Ok(count) = c.trim().parse::<u32>() else {
            continue;
        };
        let Ok(last) = t.trim().parse::<u64>() else {
            continue;
        };
        let w = w.trim();
        if w.is_empty() {
            continue;
        }
        out.push(Entry {
            word: w.to_string(),
            count: count.max(1),
            last,
        });
    }
    out
}

fn save_learned(list: &mut Vec<Entry>) {
    // Keep the store small: drop the weakest entries when it gets too big.
    if list.len() > MAX_STORED {
        list.sort_by(|a, b| b.count.cmp(&a.count).then(b.last.cmp(&a.last)));
        list.truncate(MAX_STORED);
    }
    list.sort_by(|a, b| a.word.to_lowercase().cmp(&b.word.to_lowercase()));
    util::ensure_dir(&util::state_dir());
    let mut text = String::from(
        "# count\tlast_seen\tword (managed by voxchat; `voxchat vocab clear` resets it)\n",
    );
    for e in list.iter() {
        text.push_str(&format!("{}\t{}\t{}\n", e.count, e.last, e.word));
    }
    let _ = fs::write(learned_path(), text);
}

fn word_limit(cfg: &Config) -> usize {
    cfg.vocab_max_words.clamp(10, 200)
}

static PROMPT_CACHE: std::sync::Mutex<Option<(String, String)>> = std::sync::Mutex::new(None);

fn file_sig(p: &std::path::Path) -> (u64, u64) {
    fs::metadata(p)
        .map(|m| {
            let ms = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            (m.len(), ms)
        })
        .unwrap_or((0, 0))
}

/// Build the whisper hint from seed words + learned words, de-duplicated and
/// capped. Returns an empty string when vocabulary learning is off.
pub fn build_prompt(cfg: &Config) -> String {
    if !cfg.vocab {
        return String::new();
    }
    let max = word_limit(cfg);
    // Cache the prompt; it only changes when the vocab files change.
    let key = format!(
        "{}|{:?}|{:?}",
        max,
        file_sig(&seed_path()),
        file_sig(&learned_path())
    );
    if let Some((k, v)) = PROMPT_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        if *k == key {
            return v.clone();
        }
    }
    let prompt = build_prompt_uncached(cfg, max);
    *PROMPT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, prompt.clone()));
    prompt
}

fn build_prompt_uncached(cfg: &Config, max: usize) -> String {
    let _ = cfg;
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    let mut words = 0usize;
    // Reserve words for the "Hi there. Names:" lead-in (whisper transcribes
    // better with a natural sentence before the list than with a bare list).
    let budget = max.saturating_sub(3);
    for w in seed_words() {
        let key = w.to_lowercase();
        let n = w.split_whitespace().count();
        if seen.contains(&key) || words + n > budget {
            continue;
        }
        seen.insert(key);
        words += n;
        out.push(w);
    }
    let mut learned = load_learned();
    // Most frequent first; newer wins ties.
    learned.sort_by(|a, b| b.count.cmp(&a.count).then(b.last.cmp(&a.last)));
    for e in learned {
        let key = e.word.to_lowercase();
        if seen.contains(&key) || out.len() >= 400 {
            continue;
        }
        let n = e.word.split_whitespace().count();
        if words + n > budget {
            continue;
        }
        seen.insert(key);
        words += n;
        out.push(e.word);
    }
    if out.is_empty() {
        return String::new();
    }
    format!("Hi there. Names: {}.", out.join(", "))
}

/// Number of words in the hint and how many came from the learned store.
pub fn prompt_stats(cfg: &Config) -> (usize, usize) {
    let prompt = build_prompt(cfg);
    let total = prompt.split_whitespace().count();
    let seed: HashSet<String> = seed_words().iter().map(|w| w.to_lowercase()).collect();
    let learned = load_learned()
        .into_iter()
        .filter(|e| !seed.contains(&e.word.to_lowercase()))
        .count();
    (total, learned)
}

fn is_stop(w: &str) -> bool {
    let l = w.to_lowercase();
    STOP.split_whitespace().any(|s| s == l)
}

/// True for names, acronyms, file/tool names: VoxChat, OpenGL, wl-copy,
/// whisper.cpp, C++, RTX3060.
fn is_strong(w: &str) -> bool {
    let chars: Vec<char> = w.chars().collect();
    if chars.is_empty() {
        return false;
    }
    if chars.len() > 1 && chars[1..].iter().any(|c| c.is_uppercase()) {
        return true;
    }
    if chars.iter().any(|c| c.is_ascii_digit()) {
        return true;
    }
    if w.contains('.') || w.contains('_') || w.contains('+') || w.contains('#') {
        return true;
    }
    false
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = if a[i - 1].eq_ignore_ascii_case(&b[j - 1]) {
                0
            } else {
                1
            };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// True when `word` is a near-miss typo of a word we already know.
fn near_known(word: &str, known: &[String]) -> bool {
    for k in known {
        if k.eq_ignore_ascii_case(word) {
            return true;
        }
        let min_len = word.chars().count().min(k.chars().count());
        if min_len >= 5 && edit_distance(word, k) <= 1 {
            return true;
        }
    }
    false
}

fn clean_token(raw: &str) -> Option<String> {
    let t = raw.trim_matches(|c: char| {
        matches!(
            c,
            '.' | ','
                | ';'
                | ':'
                | '!'
                | '?'
                | '"'
                | '\''
                | '’'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '<'
                | '>'
                | '*'
                | '`'
                | '|'
                | '='
                | '“'
                | '”'
        )
    });
    if t.len() < 3 || t.len() > 28 {
        return None;
    }
    if t.contains('/') || t.contains('@') || t.contains('\\') || t.contains("://") {
        return None;
    }
    let chars: Vec<char> = t.chars().collect();
    if !chars[0].is_ascii_alphabetic() {
        return None;
    }
    let mut letters = 0;
    let mut digits = 0;
    for c in &chars {
        if c.is_ascii_alphabetic() {
            letters += 1;
        } else if c.is_ascii_digit() {
            digits += 1;
        } else if !matches!(c, '.' | '-' | '_' | '+' | '#' | '\'') {
            return None;
        }
    }
    if letters < 2 || digits > 6 {
        return None;
    }
    Some(t.to_string())
}

fn split_tokens(text: &str) -> Vec<String> {
    text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                ',' | ';'
                    | '!'
                    | '?'
                    | '"'
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '<'
                    | '>'
                    | '|'
                    | '`'
                    | '*'
                    | '='
            )
    })
    .filter_map(clean_token)
    .collect()
}

/// Add (or boost) one word in the learned store. Returns true when it is new.
pub fn add_learned(word: &str, weight: u32) -> bool {
    let w = word.trim();
    if w.len() < 3 || w.len() > 28 || is_stop(w) {
        return false;
    }
    let key = w.to_lowercase();
    // Already known, or a one-letter typo of a known word? Do not learn it.
    let seeds = seed_words();
    let mut list = load_learned();
    let mut known: Vec<String> = seeds.clone();
    known.extend(list.iter().map(|e| e.word.clone()));
    if near_known(w, &known) {
        return false;
    }
    if seeds.iter().any(|s| s.to_lowercase() == key) {
        return false;
    }
    let now = now_unix();
    if let Some(e) = list.iter_mut().find(|e| e.word.to_lowercase() == key) {
        e.count = e.count.saturating_add(weight.max(1)).min(50);
        e.last = now;
        save_learned(&mut list);
        return false;
    }
    list.push(Entry {
        word: w.to_string(),
        count: weight.max(1).min(50),
        last: now,
    });
    save_learned(&mut list);
    true
}

/// Pick vocabulary candidates from a batch of free text (what Nick typed).
/// Strong names (CamelCase, digits, dot/dash names) count at once; plain
/// lowercase words need to repeat; common English words are ignored.
pub fn learn_from_texts(texts: &[String]) -> Vec<String> {
    let mut counts: HashMap<String, (String, u32)> = HashMap::new();
    for t in texts {
        for tok in split_tokens(t) {
            let key = tok.to_lowercase();
            if is_stop(&tok) {
                continue;
            }
            let e = counts.entry(key).or_insert((tok.clone(), 0));
            e.1 += 1;
        }
    }
    let mut added = Vec::new();
    for (_key, (word, n)) in counts {
        // Only clear names are taken from Freebuff text: CamelCase or dotted
        // tool names, or a capitalized word that shows up more than once.
        // Plain lowercase words are skipped: they are usually typos or prose.
        let strong = is_strong(&word);
        let capitalized = word
            .chars()
            .next()
            .map(|c| c.is_uppercase())
            .unwrap_or(false);
        let accept = strong || (capitalized && n >= 2);
        if !accept {
            continue;
        }
        let weight = if strong { n.min(3) } else { n.min(2) };
        if add_learned(&word, weight) {
            added.push(word);
        }
    }
    added.sort();
    added
}

/// Learn from a correction: the words in `observed` (what Nick selected or
/// copied after a dictation) that were not in the injected text.
pub fn learn_from_correction(injected: &str, observed: &[String]) -> Vec<String> {
    let known: HashSet<String> = split_tokens(injected)
        .iter()
        .map(|t| t.to_lowercase())
        .collect();
    let mut added = Vec::new();
    for obs in observed {
        for tok in split_tokens(obs) {
            let key = tok.to_lowercase();
            if known.contains(&key) || is_stop(&tok) {
                continue;
            }
            if add_learned(&tok, 2) {
                added.push(tok);
            }
        }
    }
    added.sort();
    added.dedup();
    added
}

fn load_seen() -> Vec<String> {
    fs::read_to_string(seen_path())
        .map(|t| {
            t.lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn save_seen(ids: &[String]) {
    util::ensure_dir(&util::state_dir());
    let start = ids.len().saturating_sub(MAX_SEEN);
    let _ = fs::write(seen_path(), ids[start..].join("\n"));
}

/// One learning pass over the text Nick typed in Freebuff Desktop. Reads the
/// same local IndexedDB write-ahead logs as auto-read, through the Node
/// helper (`freebuff-replies.cjs --texts`). Returns the words added.
pub fn learn_from_freebuff(cfg: &Config) -> Result<Vec<String>, String> {
    if !cfg.watcher.exists() {
        return Err(format!("watcher missing at {}", cfg.watcher.display()));
    }
    let node = util::which("node").ok_or("node not found")?;
    let out = Command::new(node)
        .arg(&cfg.watcher)
        .arg("--texts")
        .output()
        .map_err(|e| format!("cannot run texts helper: {}", e))?;
    if !out.status.success() {
        return Err(format!(
            "texts helper failed: {}",
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(160)
                .collect::<String>()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut seen = load_seen();
    let seen_set: HashSet<String> = seen.iter().cloned().collect();
    let mut fresh: Vec<String> = Vec::new();
    let mut new_ids: Vec<String> = Vec::new();
    for line in stdout.lines() {
        let Some(rest) = line.strip_prefix("FBTEXT ") else {
            continue;
        };
        let mut it = rest.splitn(3, ' ');
        let (Some(id), Some(_ms), Some(b64)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        if seen_set.contains(id) {
            continue;
        }
        if let Some(bytes) = util::base64_decode(b64) {
            let text = String::from_utf8_lossy(&bytes).to_string();
            if !text.trim().is_empty() {
                fresh.push(text);
                new_ids.push(id.to_string());
            }
        }
    }
    if fresh.is_empty() {
        return Ok(Vec::new());
    }
    let added = learn_from_texts(&fresh);
    seen.extend(new_ids);
    save_seen(&seen);
    Ok(added)
}

/// CLI: show the current hint and the learned words.
pub fn show(cfg: &Config) {
    let prompt = build_prompt(cfg);
    let total = prompt.split_whitespace().count();
    println!("# vocabulary file: {}", seed_path().display());
    println!("# learned store:   {}", learned_path().display());
    println!(
        "# hint words:      {} (cap {} words)",
        total,
        word_limit(cfg)
    );
    if prompt.is_empty() {
        println!("# hint: (empty)");
    } else {
        println!("# hint: {}", prompt);
    }
    let learned = load_learned();
    if learned.is_empty() {
        println!("# learned words: none yet");
        return;
    }
    let mut list = learned;
    list.sort_by(|a, b| b.count.cmp(&a.count).then(b.last.cmp(&a.last)));
    println!("# learned words ({}):", list.len());
    let now = now_unix();
    for e in list {
        let age_days = now.saturating_sub(e.last) / 86400;
        println!("{:<24} seen {}x, last {} d ago", e.word, e.count, age_days);
    }
}

/// CLI: clear learned words (and optionally reset the seed file).
pub fn clear(all: bool) {
    let _ = fs::remove_file(learned_path());
    if all {
        init_seed(true);
    }
    println!(
        "cleared {}",
        if all {
            "learned words and reset vocab.txt"
        } else {
            "learned words"
        }
    );
}
