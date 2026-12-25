use crate::date::{Date, Weekday};
use crate::domain::{
    FailureStage, LunchItem, LunchState, NoLunchReason, RestaurantId, RestaurantMeta, SourceError,
    SourceKind,
};
use crate::restaurants::{
    RestaurantSource,
    utils::{fetch_body, normalize_text, parse_swedish_weekday, visible_text_lines},
};

pub struct Svinn;

impl RestaurantSource for Svinn {
    fn meta(&self) -> RestaurantMeta {
        RestaurantMeta {
            id: RestaurantId::Svinn,
            display_name: "Restaurang Svinn",
            source_url: "https://svinn.kvartersmenyn.se/",
            source_kind: SourceKind::HtmlWeekdayText,
        }
    }

    fn lunch_for(&self, date: Date) -> LunchState {
        // The week 52 menu announces a holiday break starting December 23.
        let holiday_break =
            Date::from_calendar_date(2026, 12, 23)..Date::from_calendar_date(2027, 1, 7);
        if holiday_break.contains(&date) {
            return LunchState::NoLunchToday {
                weekday: date.weekday,
                reason: NoLunchReason::Closed,
            };
        }

        match fetch_body(self.meta().source_url) {
            Ok(body) => {
                parse_lunch(&body, date.weekday).unwrap_or_else(|error| LunchState::Unavailable {
                    stage: FailureStage::Parse,
                    error,
                })
            }
            Err(error) => LunchState::Unavailable {
                stage: FailureStage::Fetch,
                error,
            },
        }
    }
}

pub fn parse_lunch(body: &str, weekday: Weekday) -> Result<LunchState, SourceError> {
    if matches!(weekday, Weekday::Saturday | Weekday::Sunday) {
        return Ok(LunchState::NoLunchToday {
            weekday,
            reason: NoLunchReason::Weekend,
        });
    }

    let menu_lines = menu_lines(body)?;
    let day_lines = find_weekday_lines(&menu_lines, weekday);

    if day_lines.is_empty() {
        if menu_lines.iter().any(|line| is_empty_menu_notice(line)) {
            return Ok(LunchState::NoLunchToday {
                weekday,
                reason: NoLunchReason::EmptyMenu,
            });
        }

        return Ok(LunchState::NoLunchToday {
            weekday,
            reason: NoLunchReason::MissingDay,
        });
    }

    let mut items = parse_items(day_lines);

    if items.is_empty() {
        return Ok(LunchState::NoLunchToday {
            weekday,
            reason: NoLunchReason::EmptyMenu,
        });
    }

    items.extend(parse_extra_items(&menu_lines));

    Ok(LunchState::Available {
        weekday,
        items,
        notes: Vec::new(),
    })
}

fn menu_lines(body: &str) -> Result<Vec<String>, SourceError> {
    let Some(lunch_menu_start) = body.find("Lunchmeny") else {
        return Err(SourceError::MissingExpectedElement("Lunchmeny"));
    };
    let Some(menu_start) = body[lunch_menu_start..].find("<div class=\"meny\"") else {
        return Err(SourceError::MissingExpectedElement("menu div"));
    };
    let menu_start = lunch_menu_start + menu_start;
    let menu_body = &body[menu_start..];

    Ok(visible_text_lines(&strip_hidden_garbage(menu_body)))
}

fn parse_extra_items(lines: &[String]) -> Vec<LunchItem> {
    let mut items = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let heading = line.to_uppercase();
        let is_standing =
            heading.starts_with("EXTRA HOS SVINN") || heading.starts_with("ALLTID HOS SVINN");
        let is_limited = is_limited_extra_heading(line);
        if !is_standing && !is_limited {
            continue;
        }

        let description = lines[index + 1..]
            .iter()
            .take_while(|line| !is_non_day_section(line) && parse_swedish_weekday(line).is_none())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" ");
        if !description.is_empty() {
            let qualifier = if is_limited {
                " (Först till kvarn)"
            } else {
                ""
            };
            items.push(lunch_item(&format!(
                "Extra hos Svinn: {description}{qualifier}"
            )));
        }
    }
    items
}

fn find_weekday_lines(lines: &[String], weekday: Weekday) -> Vec<String> {
    let Some(day_start) = lines
        .iter()
        .position(|line| parse_swedish_weekday(line) == Some(weekday))
    else {
        return Vec::new();
    };
    let day_end = lines[day_start + 1..]
        .iter()
        .position(|line| parse_swedish_weekday(line).is_some() || is_non_day_section(line))
        .map_or(lines.len(), |position| day_start + 1 + position);

    lines[day_start + 1..day_end].to_vec()
}

fn parse_items(lines: Vec<String>) -> Vec<LunchItem> {
    let lines = lines
        .into_iter()
        .filter(|line| is_dish_line(line))
        .collect::<Vec<_>>();

    match lines.as_slice() {
        [] => Vec::new(),
        [single] => vec![lunch_item(single)],
        [first, second] => vec![lunch_item(first), lunch_item(second)],
        lines => split_two_items(lines)
            .into_iter()
            .map(|description| lunch_item(&description))
            .collect(),
    }
}

fn split_two_items(lines: &[String]) -> Vec<String> {
    let second_title = (1..lines.len())
        .find(|&index| starts_with_uppercase(&lines[index]) && index >= lines.len() / 2)
        .unwrap_or(lines.len());

    [
        join_lines(&lines[..second_title]),
        join_lines(&lines[second_title..]),
    ]
    .into_iter()
    .filter(|description| !description.is_empty())
    .collect()
}

fn lunch_item(description: &str) -> LunchItem {
    LunchItem {
        description: join_sentence(description),
    }
}

fn join_lines(lines: &[String]) -> String {
    join_sentence(&lines.join(" "))
}

fn join_sentence(value: &str) -> String {
    normalize_text(value)
}

fn starts_with_uppercase(value: &str) -> bool {
    value
        .chars()
        .find(|character| character.is_alphabetic())
        .is_some_and(char::is_uppercase)
}

fn strip_hidden_garbage(body: &str) -> String {
    let mut stripped = String::new();
    let mut rest = body;

    while let Some(start) = rest.find("<i") {
        stripped.push_str(&rest[..start]);
        let tag_and_after = &rest[start..];
        let Some(tag_end) = tag_and_after.find('>') else {
            rest = "";
            break;
        };
        let tag = &tag_and_after[..=tag_end];

        if tag.contains("opacity: 0.1") {
            if let Some(end) = tag_and_after[tag_end + 1..].find("</i>") {
                rest = &tag_and_after[tag_end + 1 + end + "</i>".len()..];
            } else {
                rest = "";
                break;
            }
        } else {
            stripped.push_str(tag);
            rest = &tag_and_after[tag_end + 1..];
        }
    }

    stripped.push_str(rest);
    stripped
}

fn is_non_day_section(line: &str) -> bool {
    let normalized = line.trim().to_uppercase();

    normalized.starts_with("DAGENS LUNCH")
        || normalized.starts_with("ALLTID HOS SVINN")
        || normalized.starts_with("EXTRA HOS SVINN")
        || is_limited_extra_heading(line)
        || normalized.starts_with("PRIS:")
}

fn is_limited_extra_heading(line: &str) -> bool {
    line.trim()
        .trim_start_matches(['"', '“', '”'])
        .to_uppercase()
        .starts_with("FÖRST TILL KVARN")
}

fn is_dish_line(line: &str) -> bool {
    if parse_swedish_weekday(line).is_some() || is_non_day_section(line) {
        return false;
    }

    let normalized = line.trim().to_uppercase();

    !normalized.starts_with("SEN TAR VI HELG")
}

fn is_empty_menu_notice(line: &str) -> bool {
    line.trim()
        .to_uppercase()
        .starts_with("JUST NU HAR VI INGEN LUNCHMATSEDEL")
}

#[cfg(test)]
mod tests {
    use super::*;

    const KVM_MENU: &str = r#"
        <h5>Lunchmeny</h5>
        <p>11:00 - 14:00</p>
        <p>Pris 119:-</p>
        <p><b>VECKA 21, 2026</b></p>
        <div class="meny">
            <strong>Måndag</strong><br>
            Kalvfärsbiff<br>
            saftig och kryddig med lökfrästa ärtor, skysås, krämig potatispuré samt rårörda lingon.<br>
            Vegetarisk ärtfärsbiff<br>
            saftig och kryddig saftig och kryddig med lökfrästa ärtor,<i style="opacity: 0.1;color: #eee;">pogre</i><br>
            skysås, krämig potatispuré samt rårörda lingon.<i style="opacity: 0.1;color: #eee;">f</i><br>
            <br>
            <strong>Onsdag</strong><br />
            Saltimbocca på fläskkött fylld med lufttorkad skinka, serveras med krämig parmesanpolenta, balasamicosky samt toppas med syrlig äppel och ruccolasallad<br />
            Kikärts falafel<br />
            serveras med krämig parmesanpolenta, balasamicosky samt toppas med syrlig äppel och ruccolasallad<br />
            <br />
            <strong>Torsdag</strong><br />
            Frasig kycklingschnitzel<br />
            Serveras med romescosås, grillad paprika, zucchinisallad, picklad rödlök och krispig örtrostad potatis.<br />
            Frasig majs och morotsbiff<br />
            rostad broccoli, timjanssky, dragonsmör samt picklad rödlök och krispig örtrostad potatis.<br />
            <br />
            <strong>Dagens Lunch<br />Serveras kl. 11. 00–14. 00. Pris: 119 kr</strong>
        </div>
    "#;

    #[test]
    fn friday_stops_before_extra_hos_svinn() {
        let body = r#"
            <h5>Lunchmeny</h5>
            <div class="meny">
                <strong>Fredag</strong><br>
                Boeuf Bourguignon<br>
                Vegetarisk Bourguignon<br>
                <strong>Extra hos Svinn</strong><br>
                Köttbullar, 119 kr<br>
                Serveras med potatismos och gräddsås.<br>
                <strong>Dagens Lunch</strong>
            </div>
        "#;

        assert_eq!(
            find_weekday_lines(&menu_lines(body).unwrap(), Weekday::Friday),
            ["Boeuf Bourguignon", "Vegetarisk Bourguignon"]
        );
    }

    #[test]
    fn adds_extras_to_each_available_day_without_duplicating_friday() {
        let body = r#"
            <h5>Lunchmeny</h5>
            <div class="meny">
                <strong>Måndag</strong><br>Pannbiff<br>Vegetarisk biff<br>
                <strong>Fredag</strong><br>Boeuf Bourguignon<br>Vegetarisk Bourguignon<br>
                <strong>Extra hos Svinn</strong><br>
                Köttbullar, 119 kr<br>Serveras med potatismos.<br>
                <strong>”Först till kvarn” (Dagspris)</strong><br>
                Quinoasallad 129 kr<br>Med kyckling, tofu eller halloumi.<br>
                <strong>Dagens Lunch</strong><br>Inklusive kaffe.<br>
                <strong>PRIS: 125:-</strong>
            </div>
        "#;

        for weekday in [Weekday::Monday, Weekday::Friday] {
            let LunchState::Available { items, .. } = parse_lunch(body, weekday).unwrap() else {
                panic!("expected lunch for {weekday}");
            };
            assert_eq!(items.len(), 4);
            assert_eq!(
                items[2].description,
                "Extra hos Svinn: Köttbullar, 119 kr Serveras med potatismos."
            );
            assert_eq!(
                items[3].description,
                "Extra hos Svinn: Quinoasallad 129 kr Med kyckling, tofu eller halloumi. (Först till kvarn)"
            );
        }
        for (weekday, reason) in [
            (Weekday::Tuesday, NoLunchReason::MissingDay),
            (Weekday::Saturday, NoLunchReason::Weekend),
        ] {
            assert_eq!(
                parse_lunch(body, weekday),
                Ok(LunchState::NoLunchToday { weekday, reason })
            );
        }
    }

    #[test]
    fn parses_wednesday_lunch_items() {
        let lunch = parse_lunch(KVM_MENU, Weekday::Wednesday).unwrap();

        assert_eq!(
            lunch,
            LunchState::Available {
                weekday: Weekday::Wednesday,
                items: vec![
                    LunchItem {
                        description: "Saltimbocca på fläskkött fylld med lufttorkad skinka, serveras med krämig parmesanpolenta, balasamicosky samt toppas med syrlig äppel och ruccolasallad".to_string(),
                    },
                    LunchItem {
                        description: "Kikärts falafel serveras med krämig parmesanpolenta, balasamicosky samt toppas med syrlig äppel och ruccolasallad".to_string(),
                    },
                ],
                notes: Vec::new(),
            }
        );
    }

    #[test]
    fn returns_weekend_no_lunch() {
        assert_eq!(
            parse_lunch(KVM_MENU, Weekday::Saturday),
            Ok(LunchState::NoLunchToday {
                weekday: Weekday::Saturday,
                reason: NoLunchReason::Weekend,
            })
        );
    }

    #[test]
    fn returns_missing_day_when_weekday_is_absent() {
        assert_eq!(
            parse_lunch(KVM_MENU, Weekday::Friday),
            Ok(LunchState::NoLunchToday {
                weekday: Weekday::Friday,
                reason: NoLunchReason::MissingDay,
            })
        );
    }

    #[test]
    fn returns_empty_menu_for_kvartersmenyn_no_menu_notice() {
        let body = r#"
            <h5>Lunchmeny</h5>
            <p>11:00 - 14:00</p>
            <p>Pris 119:-</p>
            <p><b>VECKA 22, 2026</b></p>
            <div class="day">
                <div class="meny" style="clear:left;line-height:1.6em;padding-bottom:2em;">
                    <b>Just nu har vi ingen lunchmatsedel<br><br>
                    tillgänglig, se gärna vår<br><br>
                    à la cartemeny eller kom förbi<i style="opacity: 0.1;color: #eee;">pogre</i><br><br>
                    och se vad vi har att erbjuda!<i style="opacity: 0.1;color: #eee;">f</i><br><br>
                    Välkomna!</b><br>
                </div>
                <div class="meny" style="clear:left;line-height:1.6em;padding-top:2em;border-top:1px solid #191e4f">
                    <b>PRIS: 119:-</b><br />Inkl. sallad, hembakt bröd<br />
                    <b>Öppet:</b> <b>Mån-Fre</b> 11:00-14:00
                </div>
            </div>
        "#;

        assert_eq!(
            parse_lunch(body, Weekday::Monday),
            Ok(LunchState::NoLunchToday {
                weekday: Weekday::Monday,
                reason: NoLunchReason::EmptyMenu,
            })
        );
    }
}
