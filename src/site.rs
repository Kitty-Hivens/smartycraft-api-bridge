//! Their site's own markup, read here instead of in a launcher.
//!
//! Two pages: the paginated news archive and a player's public profile. Both were parsed on the
//! player's machine until now, which meant a player whose provider does not route to SmartyCraft got
//! no archive and no clan standing at all. Read here, they arrive like everything else.
//!
//! Every field is anchored on a class or an id rather than on position, so a change to the layout
//! around it does not move it. Nothing panics and nothing fails the page: a block whose id or title
//! cannot be read is dropped and the rest still parses, because a feed missing one entry is worth
//! more than an error in place of the page. A page that yields nothing at all is how the caller
//! learns the markup moved.
//!
//! Ported from the launcher's own parsers, which is where the reasons behind each anchor come from.

/// One entry of the archive, with its pictures already resolved to addresses a launcher can fetch.
pub struct Entry {
    pub id: i64,
    pub title: String,
    pub views: i64,
    pub posted_at: i64,
    pub image: Option<String>,
    pub thumbnail: Option<String>,
}

/// A page of the archive.
pub struct Page {
    pub entries: Vec<Entry>,
    pub page: u32,
    pub total_pages: u32,
    /// True when this is what could still be answered after the archive could not be read: a floor
    /// rather than the feed. A surface that knows the difference can offer a reload instead of
    /// taking three entries for the whole archive.
    pub fallback: bool,
}

/// One player as their public page and the site's picture paths describe them.
pub struct Player {
    pub role: ClanRole,
    pub skin: String,
    pub cape: String,
}

/// Where a player stands in a clan, which is what the cape upload is gated on.
#[derive(Debug, PartialEq, Eq)]
pub enum ClanRole {
    Leader,
    NotLeader,
    NoClan,
    /// The page could not be read as a profile at all. A first-class answer: a maintenance page or a
    /// search redirect carries no clan link either, and reading that as "no clan" would lock a
    /// legitimate leader out of their own cape.
    Unknown,
}

const BLOCK_MARK: &str = "<div id=\"news";
const IMAGE_CLASS: &str = "news-block-img";
const IMAGE_ROOT: &str = "images/news/";
const THUMB_ROOT: &str = "images/news/mini/";
const DATE_CLASS: &str = "news-date-block";
const DESC_CLASS: &str = "news-desc";
// Input and not output: these are the literals their page is written in, matched against its markup.
// They belong to the site's wire format the way an element class does.
const VIEWS_MARK: &str = " просмотр";
const TIME_MARK: &str = " в ";
const LEADER_MARK: &str = "лидер";

/// Reads an index page. [pictures] is where the picture addresses are rebuilt against, which is this
/// service and not the site: a player who cannot reach the site cannot fetch its pictures either.
pub fn news(html: &str, pictures: &str, page: u32) -> Page {
    Page {
        entries: blocks(html)
            .iter()
            .filter_map(|block| entry(block, pictures))
            .collect(),
        page,
        total_pages: total_pages(html),
        fallback: false,
    }
}

/// How many pages the archive has, from the pager's own count. One where there is no pager, since a
/// page with none is the whole feed.
fn total_pages(html: &str) -> u32 {
    between(html, "<span class=\"page-total\">", "</span>")
        .and_then(|value| value.trim().parse::<u32>().ok())
        .map(|count| count.max(1))
        .unwrap_or(1)
}

/// Each entry's markup, split on the div that carries its news id.
fn blocks(html: &str) -> Vec<&str> {
    let mut marks = Vec::new();
    let mut at = 0usize;
    while let Some(found) = html[at..].find(BLOCK_MARK) {
        let start = at + found;
        marks.push(start);
        at = start + BLOCK_MARK.len();
    }
    marks
        .iter()
        .enumerate()
        .map(|(i, start)| &html[*start..marks.get(i + 1).copied().unwrap_or(html.len())])
        .collect()
}

fn entry(block: &str, pictures: &str) -> Option<Entry> {
    let id: i64 = between(block, BLOCK_MARK, "\"")?.parse().ok()?;
    // The headline comes from the entry's own link to itself rather than from "the first h1 in the
    // block": the date tile above it is written with h1s too.
    let title = text(between(
        block,
        &format!("<a href=\"news{id}#full\">"),
        "</a>",
    )?);
    if title.is_empty() {
        return None;
    }
    let source = image_src(block);
    Some(Entry {
        id,
        title,
        views: views(block),
        posted_at: posted_at(block),
        image: source.as_deref().map(|src| absolute(src, pictures)),
        thumbnail: source
            .as_deref()
            .and_then(thumbnail_of)
            .map(|src| absolute(&src, pictures)),
    })
}

/// The entry's picture as the page writes it. The tag carries its attributes in no guaranteed order,
/// so the class picks the tag and the source is read out of that tag rather than out of the block.
fn image_src(block: &str) -> Option<String> {
    let tag = tags(block, "<img ")
        .into_iter()
        .find(|tag| tag.contains(IMAGE_CLASS))?;
    let src = between(tag, "src=\"", "\"")?;
    if src.is_empty() {
        return None;
    }
    Some(src.to_string())
}

/// The thumbnail the site keeps beside a news picture: the same path with one directory inserted.
/// Only paths under the news picture root have one, and a path that already names it is its own.
fn thumbnail_of(src: &str) -> Option<String> {
    if src.contains(THUMB_ROOT) {
        return Some(src.to_string());
    }
    if src.contains(IMAGE_ROOT) {
        return Some(src.replacen(IMAGE_ROOT, THUMB_ROOT, 1));
    }
    None
}

fn absolute(src: &str, base: &str) -> String {
    let base = base.trim_end_matches('/');
    if src.starts_with("http://") || src.starts_with("https://") {
        // An absolute address the markup wrote, pointed back at this service: the path is what the
        // forward carries, and the host it named is the one the player cannot reach.
        let path = src.splitn(4, '/').nth(3).unwrap_or("");
        return format!("{base}/{path}");
    }
    if let Some(rest) = src.strip_prefix('/') {
        return format!("{base}/{rest}");
    }
    format!("{base}/{src}")
}

/// The view count, read out of the counters strip rather than out of the block: an entry's own text
/// may well contain the word, and the number in front of that one is not a view count. The word
/// declines with the number, so only the number is read.
fn views(block: &str) -> i64 {
    let Some(strip) = block.find(DESC_CLASS) else {
        return 0;
    };
    let rest = &block[strip..];
    let Some(at) = rest.find(VIEWS_MARK) else {
        return 0;
    };
    let Some(open) = rest[..at].rfind("<h1>") else {
        return 0;
    };
    rest[open + 4..at].trim().parse().unwrap_or(0)
}

/// Publication time as an epoch second, 0 where the block carries none that reads.
///
/// The date tile holds the day, the month and the year, and the tooltip beside it holds the time of
/// day. Read together they are a timestamp, written in Moscow time.
fn posted_at(block: &str) -> i64 {
    let Some(tile) = block.find(DATE_CLASS) else {
        return 0;
    };
    let rest = &block[tile..];
    let Some(day) = between(rest, "<h1>", "</h1>").and_then(|d| d.trim().parse::<i64>().ok())
    else {
        return 0;
    };
    let Some(stamp) = between(rest, "<h2>", "</h2>") else {
        return 0;
    };
    let parts: Vec<&str> = stamp
        .split("<br />")
        .flat_map(|p| p.split("<br/>"))
        .flat_map(|p| p.split("<br>"))
        .collect();
    let Some(month) = parts.first().and_then(|name| month_of(name.trim())) else {
        return 0;
    };
    let Some(year) = parts.get(1).and_then(|y| y.trim().parse::<i64>().ok()) else {
        return 0;
    };
    let (hour, minute) = time_of_day(rest);
    epoch_moscow(year, month, day, hour, minute)
}

/// `... в 00:15` out of the date tile's tooltip, and midnight where it is absent.
fn time_of_day(rest: &str) -> (i64, i64) {
    let Some(tip) = between(rest, "title=\"", "\"") else {
        return (0, 0);
    };
    let Some(at) = tip.find(TIME_MARK) else {
        return (0, 0);
    };
    let clock: Vec<&str> = tip[at + TIME_MARK.len()..]
        .trim()
        .chars()
        .take(5)
        .collect::<String>()
        .split(':')
        .map(|s| s.to_string())
        .collect::<Vec<_>>()
        .iter()
        .map(|s| Box::leak(s.clone().into_boxed_str()) as &str)
        .collect();
    let Some(hour) = clock
        .first()
        .and_then(|h| h.parse::<i64>().ok())
        .filter(|h| (0..=23).contains(h))
    else {
        return (0, 0);
    };
    let minute = clock
        .get(1)
        .and_then(|m| m.parse::<i64>().ok())
        .filter(|m| (0..=59).contains(m))
        .unwrap_or(0);
    (hour, minute)
}

/// Their month names, in the genitive the date tile writes them in.
fn month_of(name: &str) -> Option<i64> {
    Some(match name.to_lowercase().as_str() {
        "января" => 1,
        "февраля" => 2,
        "марта" => 3,
        "апреля" => 4,
        "мая" => 5,
        "июня" => 6,
        "июля" => 7,
        "августа" => 8,
        "сентября" => 9,
        "октября" => 10,
        "ноября" => 11,
        "декабря" => 12,
        _ => return None,
    })
}

/// An epoch second out of a Moscow wall clock.
///
/// Written out rather than taken from a timezone database, because this is finished history and not
/// a moving target: Moscow kept summer time until 2011, stood at UTC+4 from that March until October
/// 2014, and has been UTC+3 since with no summer time at all. The archive reaches back past both
/// changes, and an hour wrong is a day wrong for anything published near midnight, which is most of
/// it.
fn epoch_moscow(year: i64, month: i64, day: i64, hour: i64, minute: i64) -> i64 {
    let days = days_from_civil(year, month, day);
    let local = days * 86_400 + hour * 3_600 + minute * 60;
    local - moscow_offset(year, month, day) * 3_600
}

/// Moscow's offset from UTC in hours, for a date.
fn moscow_offset(year: i64, month: i64, day: i64) -> i64 {
    let date = days_from_civil(year, month, day);
    // 27 March 2011, when the clocks went forward and stayed there.
    let plus_four_from = days_from_civil(2011, 3, 27);
    // 26 October 2014, when they went back for good.
    let plus_three_from = days_from_civil(2014, 10, 26);
    if date >= plus_three_from {
        return 3;
    }
    if date >= plus_four_from {
        return 4;
    }
    // Before 2011: UTC+3 in winter and UTC+4 in summer, changing on the last Sunday of March and of
    // October, which is the rule the whole of Europe kept.
    if date >= days_from_civil(year, 3, last_sunday(year, 3))
        && date < days_from_civil(year, 10, last_sunday(year, 10))
    {
        4
    } else {
        3
    }
}

/// The day of the month of the last Sunday in it.
fn last_sunday(year: i64, month: i64) -> i64 {
    let length = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
    };
    // 1 January 1970 was a Thursday, so the epoch day of any date modulo seven gives its weekday.
    let mut day = length;
    while (days_from_civil(year, month, day) + 4).rem_euclid(7) != 0 {
        day -= 1;
    }
    day
}

/// Days since 1970-01-01 for a civil date, by the algorithm everything else uses.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Where a player stands in a clan, and whether the page is their profile at all.
///
/// The page has to prove it IS this player's profile first, through the button every profile carries,
/// because otherwise a maintenance page or a search redirect with no clan link would read as a
/// positive "no clan". Then: no clan link anywhere means no clan, a clan heading that opens with
/// their leader marker means leader, and any other clan heading (a member, a deputy) is positively
/// not the leader.
pub fn clan_role(html: &str, nick: &str) -> ClanRole {
    let lowered = html.to_lowercase();
    if !lowered.contains(&format!("stats_player_{}", nick.to_lowercase())) {
        return ClanRole::Unknown;
    }
    let heading = tags_between(html, "<h2", "</h2>")
        .into_iter()
        .find(|block| {
            let block = block.to_lowercase();
            block.contains("href=\"clan_")
                || block.contains("href='clan_")
                || block.contains("href=clan_")
        });
    match heading {
        None => ClanRole::NoClan,
        Some(block) => {
            if text(&block).to_lowercase().starts_with(LEADER_MARK) {
                ClanRole::Leader
            } else {
                ClanRole::NotLeader
            }
        }
    }
}

/// Every `<tag ...>` opening with [open], as whole tags.
fn tags<'a>(block: &'a str, open: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while let Some(found) = block[at..].find(open) {
        let start = at + found;
        let Some(end) = block[start..].find('>') else {
            break;
        };
        out.push(&block[start..start + end + 1]);
        at = start + end;
    }
    out
}

/// Every region from an opening tag to its closing one, as text.
fn tags_between(html: &str, open: &str, close: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while let Some(found) = html[at..].find(open) {
        let start = at + found;
        let Some(end) = html[start..].find(close) else {
            break;
        };
        out.push(html[start..start + end].to_string());
        at = start + end + close.len();
    }
    out
}

fn between<'a>(haystack: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let from = haystack.find(start)? + start.len();
    let to = haystack[from..].find(end)? + from;
    Some(&haystack[from..to])
}

/// Markup to reading text: tags out, entities decoded, whitespace collapsed.
fn text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    let decoded = entities(&out);
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The named references their markup uses, plus numeric ones.
fn entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let bytes: Vec<char> = raw.chars().collect();
    let mut at = 0usize;
    while at < bytes.len() {
        if bytes[at] != '&' {
            out.push(bytes[at]);
            at += 1;
            continue;
        }
        let semi = (at + 1..(at + 11).min(bytes.len())).find(|i| bytes[*i] == ';');
        let Some(semi) = semi else {
            out.push('&');
            at += 1;
            continue;
        };
        let name: String = bytes[at + 1..semi].iter().collect();
        let decoded = if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X"))
        {
            u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
        } else if let Some(decimal) = name.strip_prefix('#') {
            decimal.parse::<u32>().ok().and_then(char::from_u32)
        } else {
            match name.as_str() {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                "laquo" => Some('«'),
                "raquo" => Some('»'),
                "mdash" => Some('—'),
                "ndash" => Some('–'),
                "hellip" => Some('…'),
                _ => None,
            }
        };
        match decoded {
            Some(ch) => {
                out.push(ch);
                at = semi + 1;
            }
            None => {
                out.push('&');
                at += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(id: i64) -> String {
        format!(
            r#"<div id="news{id}" class="content-block np">
                <img src="images/news/n{id}.jpg" alt=" " class="news-block-img">
                <div class="news-date-block tip" title="curator<br />1 августа в 00:15"><h1>1</h1><h2>Августа<br />2026</h2></div>
                <h1><a href="news{id}#full">Entry &laquo;{id}&raquo;</a></h1>
                <div class="news-desc"><h1>10 просмотров</h1></div>
            </div>"#
        )
    }

    fn page(ids: &[i64], total: u32) -> String {
        let blocks: Vec<String> = ids.iter().map(|id| block(*id)).collect();
        format!(
            "<html><body>{}<span class=\"page-total\">{total}</span></body></html>",
            blocks.join("\n")
        )
    }

    #[test]
    fn an_entry_is_read_whole_and_its_pictures_point_at_this_service() {
        let read = news(&page(&[482, 481], 45), "https://bridge.example", 1);

        assert_eq!(2, read.entries.len());
        assert_eq!(45, read.total_pages);
        let first = &read.entries[0];
        assert_eq!(482, first.id);
        assert_eq!(
            "Entry «482»", first.title,
            "entities are decoded and the markup is out"
        );
        assert_eq!(10, first.views);
        assert_eq!(
            Some("https://bridge.example/images/news/n482.jpg".to_string()),
            first.image
        );
        assert_eq!(
            Some("https://bridge.example/images/news/mini/n482.jpg".to_string()),
            first.thumbnail,
            "the thumbnail is the same path with one directory inserted"
        );
    }

    #[test]
    fn a_picture_the_markup_wrote_absolutely_is_pointed_back_here() {
        // The host in the markup is the one the player cannot reach, so only the path survives.
        assert_eq!(
            "https://bridge.example/images/news/n1.jpg",
            absolute(
                "https://www.smartycraft.ru/images/news/n1.jpg",
                "https://bridge.example"
            ),
        );
    }

    #[test]
    fn the_date_tile_and_its_tooltip_are_one_timestamp_in_moscow_time() {
        let read = news(&page(&[1], 1), "https://bridge.example", 1);
        // 1 August 2026, 00:15 Moscow, which is UTC+3 by then.
        assert_eq!(epoch_moscow(2026, 8, 1, 0, 15), read.entries[0].posted_at);
        assert_eq!(1785532500, read.entries[0].posted_at);
    }

    #[test]
    fn moscow_is_read_at_the_offset_it_actually_had() {
        // Summer time, which Moscow kept until 2011.
        assert_eq!(4, moscow_offset(2010, 7, 1));
        assert_eq!(3, moscow_offset(2010, 1, 1));
        // The forward change of 2011 and the standing offset after it.
        assert_eq!(3, moscow_offset(2011, 3, 26));
        assert_eq!(4, moscow_offset(2011, 3, 27));
        assert_eq!(
            4,
            moscow_offset(2013, 1, 1),
            "no summer time, and standing at four"
        );
        // And back for good in October 2014.
        assert_eq!(4, moscow_offset(2014, 10, 25));
        assert_eq!(3, moscow_offset(2014, 10, 26));
        assert_eq!(3, moscow_offset(2026, 7, 1));
    }

    #[test]
    fn the_last_sunday_of_a_month_is_found() {
        // The days Europe actually moved its clocks on, which is what the rule is for.
        assert_eq!(28, last_sunday(2010, 3));
        assert_eq!(31, last_sunday(2010, 10));
        assert_eq!(
            27,
            last_sunday(2011, 3),
            "the forward change Russia then kept"
        );
    }

    #[test]
    fn a_page_whose_markup_moved_yields_nothing_rather_than_half_an_entry() {
        let read = news(
            "<html><body>nothing of the sort</body></html>",
            "https://bridge.example",
            3,
        );
        assert!(read.entries.is_empty());
        assert_eq!(1, read.total_pages, "no pager means this is the whole feed");
        assert_eq!(3, read.page);
    }

    #[test]
    fn a_block_with_no_readable_title_is_dropped_and_the_rest_survives() {
        let broken =
            r#"<div id="news999" class="content-block np"><h1>no link to itself</h1></div>"#;
        let read = news(
            &format!("{}{}", broken, block(42)),
            "https://bridge.example",
            1,
        );
        assert_eq!(
            vec![42],
            read.entries.iter().map(|e| e.id).collect::<Vec<_>>()
        );
    }

    fn profile(nick: &str, clan: Option<&str>, leader: bool) -> String {
        let heading = match clan {
            None => String::new(),
            Some(tag) => format!(
                "<h2>{} клана <a href=\"clan_{tag}\">{tag}</a></h2>",
                if leader {
                    "Лидер"
                } else {
                    "Участник"
                }
            ),
        };
        format!("<html><body><a href=\"stats_player_{nick}\">stats</a>{heading}</body></html>")
    }

    #[test]
    fn a_leader_a_member_and_a_player_in_no_clan_are_told_apart() {
        assert_eq!(
            ClanRole::Leader,
            clan_role(&profile("Steve", Some("WOLF"), true), "Steve")
        );
        assert_eq!(
            ClanRole::NotLeader,
            clan_role(&profile("Steve", Some("WOLF"), false), "Steve")
        );
        assert_eq!(
            ClanRole::NoClan,
            clan_role(&profile("Steve", None, false), "Steve")
        );
    }

    #[test]
    fn a_page_that_is_not_this_player_s_profile_is_unknown_and_never_a_no_clan() {
        // A maintenance page, a search redirect or somebody else's profile carries no clan link for
        // this player either, and reading that as "no clan" would lock a leader out of their cape.
        assert_eq!(
            ClanRole::Unknown,
            clan_role("<html><body>under maintenance</body></html>", "Steve")
        );
        assert_eq!(
            ClanRole::Unknown,
            clan_role(&profile("Alex", Some("WOLF"), true), "Steve")
        );
    }

    #[test]
    fn a_nick_is_matched_whatever_its_case() {
        assert_eq!(
            ClanRole::NoClan,
            clan_role(&profile("STEVE", None, false), "steve")
        );
    }
}
