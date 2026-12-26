use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;
use tauri::State;

/// Одна строка синхронизированного LRC-текста
#[derive(Debug, Clone, Serialize)]
pub struct LyricLine {
    pub time_ms: u64,
    pub text: String,
}

/// Результат поиска текста песни через LRCLIB
#[derive(Debug, Clone, Serialize)]
pub struct LyricsPayload {
    pub track_key: String,
    pub synced: bool,
    pub lines: Vec<LyricLine>,
    pub plain: Option<String>,
}

/// Кэш результатов LRCLIB по ключу трека
pub struct LyricsCache {
    pub map: Mutex<HashMap<String, Option<LyricsPayload>>>,
}

impl Default for LyricsCache {
    fn default() -> Self {
        Self {
            map: Mutex::new(HashMap::new()),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrcLibRecord {
    synced_lyrics: Option<String>,
    plain_lyrics: Option<String>,
    #[serde(default)]
    duration: Option<f64>,
}

fn lyrics_offsets_path() -> PathBuf {
    crate::settings::app_data_dir().join("lyrics_offsets.json")
}

fn lyrics_latin_cache_path() -> PathBuf {
    crate::settings::app_data_dir().join("lyrics_latin_cache.json")
}

fn load_offsets_map() -> HashMap<String, i32> {
    let path = lyrics_offsets_path();
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<HashMap<String, i32>>(&raw).ok())
        .unwrap_or_default()
}

fn save_offsets_map(map: &HashMap<String, i32>) -> Result<(), String> {
    let path = lyrics_offsets_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let json = serde_json::to_string_pretty(map).map_err(|e| format!("Serialize error: {e}"))?;
    fs::write(path, json).map_err(|e| format!("Write error: {e}"))
}

fn load_latin_cache() -> HashMap<String, Vec<String>> {
    let path = lyrics_latin_cache_path();
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<HashMap<String, Vec<String>>>(&raw).ok())
        .unwrap_or_default()
}

fn save_latin_cache(map: &HashMap<String, Vec<String>>) {
    let path = lyrics_latin_cache_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(map) {
        let _ = fs::write(path, json);
    }
}

/// Возвращает сохранённые сдвиги тайминга текста по каждому треку (track_key -> offset_ms)
#[tauri::command]
pub fn get_lyrics_offsets() -> HashMap<String, i32> {
    load_offsets_map()
}

/// Сохраняет сдвиг тайминга текста для конкретного трека (-5000..=5000 мс).
/// Значение 0 удаляет индивидуальную запись (используется глобальный offset).
#[tauri::command]
pub fn set_lyrics_offset(track_key: String, offset_ms: i32) -> Result<HashMap<String, i32>, String> {
    let mut map = load_offsets_map();
    let clamped = offset_ms.clamp(-5000, 5000);
    if track_key.trim().is_empty() {
        return Ok(map);
    }
    if clamped == 0 {
        map.remove(&track_key);
    } else {
        map.insert(track_key, clamped);
    }
    save_offsets_map(&map)?;
    Ok(map)
}

/// Загружает текст песни с LRCLIB (сначала точный /api/get, затем fallback /api/search
/// с подбором записи, ближайшей по длительности duration_ms).
#[tauri::command]
pub async fn fetch_lyrics(
    cache: State<'_, LyricsCache>,
    track_key: String,
    title: String,
    artist: String,
    album: String,
    duration_ms: u64,
    force_refresh: Option<bool>,
) -> Result<Option<LyricsPayload>, String> {
    if title.trim().is_empty() {
        return Ok(None);
    }

    let force = force_refresh.unwrap_or(false);
    if !force {
        if let Ok(guard) = cache.map.lock() {
            if let Some(cached) = guard.get(&track_key) {
                return Ok(cached.clone());
            }
        }
    }

    let (clean_title, clean_artist) = normalize_track_query(&title, &artist);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .user_agent("WinIsland/1.4.0-custom")
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let mut had_network_error = false;
    let mut record = match fetch_exact_get(&client, &clean_title, &clean_artist, &album, duration_ms).await {
        Ok(rec) => rec,
        Err(_) => {
            had_network_error = true;
            None
        }
    };
    if record.is_none() {
        match fetch_search_best(&client, &clean_title, &clean_artist, duration_ms).await {
            Ok(rec) => record = rec,
            Err(_) => {
                had_network_error = true;
            }
        }
    }

    let payload = record.and_then(|rec| build_lyrics_payload(&track_key, rec));

    // Не кэшируем отрицательный результат навсегда при сетевом сбое (например, сразу после сна)
    if payload.is_some() || !had_network_error {
        if let Ok(mut guard) = cache.map.lock() {
            if guard.len() > 80 {
                guard.clear();
            }
            guard.insert(track_key, payload.clone());
        }
    }

    Ok(payload)
}

async fn fetch_exact_get(
    client: &reqwest::Client,
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
) -> Result<Option<LrcLibRecord>, ()> {
    if artist.is_empty() {
        return Ok(None);
    }

    let mut params = vec![
        ("track_name", title.to_string()),
        ("artist_name", artist.to_string()),
    ];
    if !album.trim().is_empty() {
        params.push(("album_name", album.trim().to_string()));
    }
    if duration_ms >= 5000 {
        params.push(("duration", (duration_ms / 1000).to_string()));
    }

    let resp = client
        .get("https://lrclib.net/api/get")
        .query(&params)
        .send()
        .await
        .map_err(|_| ())?;

    if resp.status().as_u16() == 404 {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(());
    }

    Ok(resp.json::<LrcLibRecord>().await.ok())
}

async fn fetch_search_best(
    client: &reqwest::Client,
    title: &str,
    artist: &str,
    duration_ms: u64,
) -> Result<Option<LrcLibRecord>, ()> {
    let query = if artist.is_empty() {
        title.to_string()
    } else {
        format!("{artist} {title}")
    };

    let resp = client
        .get("https://lrclib.net/api/search")
        .query(&[("q", query)])
        .send()
        .await
        .map_err(|_| ())?;

    if !resp.status().is_success() {
        return Err(());
    }

    let list = resp.json::<Vec<LrcLibRecord>>().await.map_err(|_| ())?;
    if list.is_empty() {
        return Ok(None);
    }

    let target_sec = if duration_ms >= 5000 {
        Some(duration_ms as f64 / 1000.0)
    } else {
        None
    };

    // Выбираем синхронизированную запись с длительностью, наиболее близкой к текущему треку
    let best_synced_idx = list
        .iter()
        .enumerate()
        .filter(|(_, r)| {
            r.synced_lyrics
                .as_deref()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false)
        })
        .min_by(|(idx_a, a), (idx_b, b)| {
            let score = |rec: &LrcLibRecord, idx: usize| -> (u64, usize) {
                match (target_sec, rec.duration) {
                    (Some(t), Some(d)) if d > 0.0 => ((t - d).abs().round() as u64, idx),
                    (Some(_), _) => (9999, idx),
                    _ => (0, idx),
                }
            };
            score(a, *idx_a).cmp(&score(b, *idx_b))
        })
        .map(|(idx, _)| idx);

    if let Some(idx) = best_synced_idx {
        return Ok(list.into_iter().nth(idx));
    }

    Ok(list.into_iter().find(|r| {
        r.plain_lyrics
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
    }))
}

fn build_lyrics_payload(track_key: &str, rec: LrcLibRecord) -> Option<LyricsPayload> {
    if let Some(raw_lrc) = rec.synced_lyrics.as_deref() {
        let lines = parse_lrc(raw_lrc);
        if !lines.is_empty() {
            return Some(LyricsPayload {
                track_key: track_key.to_string(),
                synced: true,
                lines,
                plain: rec.plain_lyrics,
            });
        }
    }

    if let Some(raw_plain) = rec.plain_lyrics {
        let trimmed = raw_plain.trim().to_string();
        if !trimmed.is_empty() {
            return Some(LyricsPayload {
                track_key: track_key.to_string(),
                synced: false,
                lines: Vec::new(),
                plain: Some(trimmed),
            });
        }
    }

    None
}

/// Парсит строки формата `[mm:ss.xx] текст` (включая множественные таймкоды в одной строке)
fn parse_lrc(raw: &str) -> Vec<LyricLine> {
    let mut lines = Vec::new();

    for line in raw.lines() {
        let mut rest = line.trim();
        let mut timestamps = Vec::new();

        while rest.starts_with('[') {
            let Some(close_idx) = rest.find(']') else {
                break;
            };
            let tag = &rest[1..close_idx];
            if let Some(ms) = parse_lrc_timestamp(tag) {
                timestamps.push(ms);
            }
            rest = rest[close_idx + 1..].trim_start();
        }

        if timestamps.is_empty() {
            continue;
        }

        let text = rest.trim().to_string();
        if text.is_empty() {
            continue;
        }

        for time_ms in timestamps {
            lines.push(LyricLine {
                time_ms,
                text: text.clone(),
            });
        }
    }

    lines.sort_by_key(|l| l.time_ms);
    lines
}

fn parse_lrc_timestamp(tag: &str) -> Option<u64> {
    let (min_str, sec_part) = tag.split_once(':')?;
    let mins: u64 = min_str.trim().parse().ok()?;

    let (sec_str, frac_ms) = if let Some((s, frac)) = sec_part.split_once('.') {
        let f_clean = frac.trim();
        let ms = match f_clean.len() {
            0 => 0,
            1 => f_clean.parse::<u64>().ok()? * 100,
            2 => f_clean.parse::<u64>().ok()? * 10,
            _ => f_clean[..3].parse::<u64>().ok()?,
        };
        (s, ms)
    } else {
        (sec_part, 0)
    };

    let secs: u64 = sec_str.trim().parse().ok()?;
    Some((mins * 60 + secs) * 1000 + frac_ms)
}

fn normalize_track_query(raw_title: &str, raw_artist: &str) -> (String, String) {
    let mut title = raw_title.trim().to_string();
    let mut artist = raw_artist.trim().to_string();

    for marker in [
        "(Official Video)",
        "(Official Music Video)",
        "[Official Video]",
        "(Official Audio)",
        "[Official Audio]",
        "(Lyric Video)",
        "(Lyrics)",
        "[Lyrics]",
        "(MV)",
        "[MV]",
        "• YouTube",
        "| YouTube",
    ] {
        if let Some(pos) = title.to_lowercase().find(&marker.to_lowercase()) {
            title = title[..pos].trim().to_string();
        }
    }

    // В браузерах вроде YouTube исполнитель часто приходит в заголовке через " - "
    if artist.is_empty() {
        if let Some((left, right)) = title.split_once(" - ") {
            artist = left.trim().to_string();
            title = right.trim().to_string();
        }
    }

    (title, artist)
}

// ── Романзация / режим Latin для японского (Kanji/Kana), корейского, китайского и кириллицы ──

fn has_non_latin_script(text: &str) -> bool {
    text.chars().any(|c| {
        let cp = c as u32;
        (0x0400..=0x04FF).contains(&cp) // Cyrillic
            || (0x3040..=0x30FF).contains(&cp) // Hiragana + Katakana
            || (0x4E00..=0x9FFF).contains(&cp) // CJK Kanji / Hanzi
            || (0xAC00..=0xD7AF).contains(&cp) // Hangul syllables
            || (0x1100..=0x11FF).contains(&cp) // Hangul Jamo
            || (0x0600..=0x06FF).contains(&cp) // Arabic
            || (0x0E00..=0x0E7F).contains(&cp) // Thai
    })
}

fn has_cjk_ideographs(text: &str) -> bool {
    text.chars().any(|c| {
        let cp = c as u32;
        (0x4E00..=0x9FFF).contains(&cp)
            || (0x3040..=0x30FF).contains(&cp)
            || (0xAC00..=0xD7AF).contains(&cp)
    })
}

/// Транслитерирует массив строк текста в латиницу с локальным кэшем
#[tauri::command]
pub async fn romanize_lyrics(
    track_key: String,
    lines: Vec<String>,
) -> Result<Vec<String>, String> {
    if lines.is_empty() {
        return Ok(Vec::new());
    }

    // Если все строки уже на латинице — возвращаем мгновенно без кэша и сети
    if !lines.iter().any(|l| has_non_latin_script(l)) {
        return Ok(lines);
    }

    let mut disk_cache = load_latin_cache();
    if let Some(cached) = disk_cache.get(&track_key) {
        if cached.len() == lines.len() {
            return Ok(cached.clone());
        }
    }

    let needs_online = lines.iter().any(|l| has_cjk_ideographs(l));

    let mut result = if needs_online {
        if let Ok(remote) = romanize_lines_via_gtx(&lines).await {
            if remote.len() == lines.len() {
                remote
            } else {
                lines.iter().map(|l| local_romanize_line(l)).collect()
            }
        } else {
            lines.iter().map(|l| local_romanize_line(l)).collect()
        }
    } else {
        lines.iter().map(|l| local_romanize_line(l)).collect()
    };

    // Если остались необработанные символы кириллицы/кана/хангыля, доводим локальным fallback
    for (idx, line) in result.iter_mut().enumerate() {
        if line.trim().is_empty() && !lines[idx].trim().is_empty() {
            *line = local_romanize_line(&lines[idx]);
        } else if has_non_latin_script(line) && !has_cjk_ideographs(line) {
            *line = local_romanize_line(line);
        }
    }

    if disk_cache.len() > 150 {
        disk_cache.clear();
    }
    disk_cache.insert(track_key, result.clone());
    save_latin_cache(&disk_cache);

    Ok(result)
}

async fn romanize_lines_via_gtx(lines: &[String]) -> Result<Vec<String>, ()> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .user_agent("Mozilla/5.0")
        .build()
        .map_err(|_| ())?;

    let mut out = vec![String::new(); lines.len()];
    // Чанками по 18 строк, чтобы не упереться в лимит длины URL
    let chunk_size = 18usize;
    let mut start = 0usize;

    while start < lines.len() {
        let end = (start + chunk_size).min(lines.len());
        let slice = &lines[start..end];
        let joined = slice.join("\n");

        let resp = client
            .get("https://translate.googleapis.com/translate_a/single")
            .query(&[
                ("client", "gtx"),
                ("sl", "auto"),
                ("tl", "en"),
                ("dt", "rm"),
                ("q", joined.as_str()),
            ])
            .send()
            .await
            .map_err(|_| ())?;

        if !resp.status().is_success() {
            return Err(());
        }

        let json: serde_json::Value = resp.json().await.map_err(|_| ())?;
        let mut rom_text = String::new();
        if let Some(segments) = json.get(0).and_then(|v| v.as_array()) {
            for seg in segments {
                if let Some(arr) = seg.as_array() {
                    // Для dt=rm романизация исходного текста лежит в arr[3]
                    if let Some(rm) = arr.get(3).and_then(|v| v.as_str()) {
                        if !rm.is_empty() {
                            rom_text.push_str(rm);
                        }
                    } else if let Some(orig) = arr.get(1).and_then(|v| v.as_str()) {
                        rom_text.push_str(orig);
                    }
                }
            }
        }

        let split: Vec<&str> = rom_text.split('\n').collect();
        if split.len() == slice.len() {
            for (offset, part) in split.iter().enumerate() {
                let cleaned = part.trim();
                out[start + offset] = if cleaned.is_empty() {
                    local_romanize_line(&slice[offset])
                } else {
                    cleaned.to_string()
                };
            }
        } else {
            for (offset, orig) in slice.iter().enumerate() {
                out[start + offset] = local_romanize_line(orig);
            }
        }

        start = end;
    }

    Ok(out)
}

/// Локальный мгновенный fallback-романизатор (Hiragana/Katakana, Hangul, Cyrillic)
fn local_romanize_line(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;

    while i < chars.len() {
        let ch = chars[i];
        let cp = ch as u32;

        // Hangul syllable algorithmic romanization (Revised Romanization)
        if (0xAC00..=0xD7A3).contains(&cp) {
            out.push_str(&romanize_hangul(cp));
            i += 1;
            continue;
        }

        // Convert Katakana -> Hiragana for unified table lookup
        let hira = if (0x30A1..=0x30F6).contains(&cp) {
            char::from_u32(cp - 0x60).unwrap_or(ch)
        } else {
            ch
        };

        if let Some(rom) = hiragana_to_romaji(hira) {
            if hira == 'っ' {
                if let Some(next_ch) = chars.get(i + 1) {
                    let next_h = if (0x30A1..=0x30F6).contains(&(*next_ch as u32)) {
                        char::from_u32(*next_ch as u32 - 0x60).unwrap_or(*next_ch)
                    } else {
                        *next_ch
                    };
                    if let Some(next_rom) = hiragana_to_romaji(next_h) {
                        if let Some(first) = next_rom.chars().next() {
                            if first.is_ascii_alphabetic() {
                                out.push(first);
                            }
                        }
                    }
                }
            } else {
                out.push_str(rom);
            }
            i += 1;
            continue;
        }

        if let Some(cyr) = cyrillic_to_latin(ch) {
            out.push_str(cyr);
            i += 1;
            continue;
        }

        if ch == 'ー' {
            i += 1;
            continue;
        }

        out.push(ch);
        i += 1;
    }

    out
}

fn romanize_hangul(cp: u32) -> String {
    const INITIALS: [&str; 19] = [
        "g", "kk", "n", "d", "tt", "r", "m", "b", "pp", "s", "ss", "", "j", "jj", "ch", "k", "t",
        "p", "h",
    ];
    const MEDIALS: [&str; 21] = [
        "a", "ae", "ya", "yae", "eo", "e", "yeo", "ye", "o", "wa", "wae", "oe", "yo", "u", "wo",
        "we", "wi", "yu", "eu", "ui", "i",
    ];
    const FINALS: [&str; 28] = [
        "", "k", "k", "k", "n", "n", "n", "t", "l", "k", "m", "l", "l", "l", "p", "l", "m", "p",
        "p", "t", "t", "ng", "t", "t", "k", "t", "p", "t",
    ];
    let idx = cp - 0xAC00;
    let init = (idx / 588) as usize;
    let med = ((idx % 588) / 28) as usize;
    let fin = (idx % 28) as usize;
    format!("{}{}{}", INITIALS[init], MEDIALS[med], FINALS[fin])
}

fn hiragana_to_romaji(ch: char) -> Option<&'static str> {
    let s = match ch {
        'あ' => "a", 'い' => "i", 'う' => "u", 'え' => "e", 'お' => "o",
        'ぁ' => "a", 'ぃ' => "i", 'ぅ' => "u", 'ぇ' => "e", 'ぉ' => "o",
        'か' => "ka", 'き' => "ki", 'く' => "ku", 'け' => "ke", 'こ' => "ko",
        'が' => "ga", 'ぎ' => "gi", 'ぐ' => "gu", 'げ' => "ge", 'ご' => "go",
        'さ' => "sa", 'し' => "shi", 'す' => "su", 'せ' => "se", 'そ' => "so",
        'ざ' => "za", 'じ' => "ji", 'ず' => "zu", 'ぜ' => "ze", 'ぞ' => "zo",
        'た' => "ta", 'ち' => "chi", 'つ' => "tsu", 'て' => "te", 'と' => "to",
        'だ' => "da", 'ぢ' => "ji", 'づ' => "zu", 'で' => "de", 'ど' => "do",
        'な' => "na", 'に' => "ni", 'ぬ' => "nu", 'ね' => "ne", 'の' => "no",
        'は' => "ha", 'ひ' => "hi", 'ふ' => "fu", 'へ' => "he", 'ほ' => "ho",
        'ば' => "ba", 'び' => "bi", 'ぶ' => "bu", 'べ' => "be", 'ぼ' => "bo",
        'ぱ' => "pa", 'ぴ' => "pi", 'ぷ' => "pu", 'ぺ' => "pe", 'ぽ' => "po",
        'ま' => "ma", 'み' => "mi", 'む' => "mu", 'め' => "me", 'も' => "mo",
        'や' => "ya", 'ゆ' => "yu", 'よ' => "yo",
        'ゃ' => "ya", 'ゅ' => "yu", 'ょ' => "yo",
        'ら' => "ra", 'り' => "ri", 'る' => "ru", 'れ' => "re", 'ろ' => "ro",
        'わ' => "wa", 'を' => "wo", 'ん' => "n", 'っ' => "",
        _ => return None,
    };
    Some(s)
}

fn cyrillic_to_latin(ch: char) -> Option<&'static str> {
    let s = match ch {
        'а' => "a", 'А' => "A", 'б' => "b", 'Б' => "B", 'в' => "v", 'В' => "V",
        'г' => "g", 'Г' => "G", 'д' => "d", 'Д' => "D", 'е' => "e", 'Е' => "E",
        'ё' => "yo", 'Ё' => "Yo", 'ж' => "zh", 'Ж' => "Zh", 'з' => "z", 'З' => "Z",
        'и' => "i", 'И' => "I", 'й' => "y", 'Й' => "Y", 'к' => "k", 'К' => "K",
        'л' => "l", 'Л' => "L", 'м' => "m", 'М' => "M", 'н' => "n", 'Н' => "N",
        'о' => "o", 'О' => "O", 'п' => "p", 'П' => "P", 'р' => "r", 'Р' => "R",
        'с' => "s", 'С' => "S", 'т' => "t", 'Т' => "T", 'у' => "u", 'У' => "U",
        'ф' => "f", 'Ф' => "F", 'х' => "kh", 'Х' => "Kh", 'ц' => "ts", 'Ц' => "Ts",
        'ч' => "ch", 'Ч' => "Ch", 'ш' => "sh", 'Ш' => "Sh", 'щ' => "sch", 'Щ' => "Sch",
        'ъ' | 'Ъ' | 'ь' | 'Ь' => "",
        'ы' => "y", 'Ы' => "Y", 'э' => "e", 'Э' => "E",
        'ю' => "yu", 'Ю' => "Yu", 'я' => "ya", 'Я' => "Ya",
        _ => return None,
    };
    Some(s)
}
