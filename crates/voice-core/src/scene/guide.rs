//! How the agent uses the screen tools: the `ui_show` and `ui_update` descriptions (the layout
//! model, every widget kind with worked examples, whole scenes, what to avoid) and the help added
//! to a refused scene, which shows how the widget that failed is written. Every example here is
//! parsed by the tests, so none can drift from what the device accepts.

use serde_json::Value;

use super::layout::{
    self, COLUMN_WIDTH, GAP, MAX_ROWS, MIN_PLOT, Placing, ROW_HEIGHT, SCREEN_ROWS, SPACING, TITLE, card_height, content_height, preferred_height,
};
use super::{COLUMNS, IconName, MAX_CARDS, MAX_WIDGETS, Tone, content_width};

/// One widget kind: what it's for, examples, and what's easy to get wrong.
pub struct WidgetDoc {
    pub kind: &'static str,
    pub purpose: &'static str,
    pub examples: &'static [&'static str],
    pub tips: &'static str,
}

/// Every widget kind, in the order the description lists them.
pub const WIDGETS: &[WidgetDoc] = &[
    WidgetDoc {
        kind: "text",
        purpose: "a sentence or paragraph, or a big headline",
        examples: &[
            r#"{"type":"text","text":"Rain after 6 pm, about 5 mm."}"#,
            r#"{"type":"text","text":"Gate B12","size":"huge","align":"center","color":"accent"}"#,
        ],
        tips: "size is small, body (default), large or huge; align start, center or end.",
    },
    WidgetDoc {
        kind: "stat",
        purpose: "one headline number with its label",
        examples: &[
            r#"{"type":"stat","id":"outside","label":"Outside","value":16,"unit":"°C","trend":"up","color":"warn"}"#,
            r#"{"type":"stat","label":"Savings","value":"12,480","unit":"$","trend":"up","points":[11200,11650,11900,12100,12480]}"#,
        ],
        tips: "value is the figure (a number or text like \"12,480\"); unit follows it; trend is up, down or flat. \
               points (2–32 numbers) draws a small trend line (sparkline) under the figure.",
    },
    WidgetDoc {
        kind: "list",
        purpose: "entries one per line, optionally with checkboxes",
        examples: &[
            r#"{"type":"list","id":"groceries","items":["Milk","Eggs","Bread"],"checkable":true}"#,
            r#"{"type":"list","items":[{"text":"Call the plumber","detail":"before noon"},{"text":"Pay rent","checked":true}],"checkable":true}"#,
        ],
        tips: "items holds 1–20 entries: plain strings, or {text, detail?, checked?}.",
    },
    WidgetDoc {
        kind: "table",
        purpose: "rows and columns (schedules, scores, comparisons) or label/value pairs",
        examples: &[
            r#"{"type":"table","columns":[{"label":"Date"},{"label":"Opponent"},{"label":"Time","align":"end"}],"rows":[["Sat Mar 7","Riverside","3:30 PM"],["Sat Mar 14","at Hilltop","12:00 PM"]],"striped":true}"#,
            r#"{"type":"table","rows":[["Sunrise","6:52 AM"],["Sunset","5:08 PM"],["Daylight","10 h 16 min"]]}"#,
        ],
        tips: "rows is a list of rows, each a list of 1–5 cells written as strings; up to 12 rows (show the most \
               relevant). columns gives the header labels; without columns, rows of two cells read as label/value pairs. \
               Numbers align to the end unless a column's align says otherwise.",
    },
    WidgetDoc {
        kind: "chart",
        purpose: "numbers over time or by category, as a line, a filled area or bars",
        examples: &[
            r#"{"type":"chart","label":"Steps (thousands)","style":"bars","points":[3,5,2],"labels":["Mon","Tue","Wed"],"values":true}"#,
            r#"{"type":"chart","label":"Temperature today","unit":"°","style":"line","points":[48,52,61,66,63,55],"labels":["6a","9a","12p","3p","6p","9p"],"y_min":40,"y_max":70}"#,
            r#"{"type":"chart","label":"Rain chance","unit":"%","style":"area","points":[10,20,60,80,40],"labels":["2p","3p","4p","5p","6p"],"y_min":0,"y_max":100,"color":"info","height":"small"}"#,
            r#"{"type":"chart","label":"Highs and lows","unit":"°","series":[{"name":"High","points":[63,65,71,68],"color":"warn"},{"name":"Low","points":[46,48,52,50],"color":"info"}],"labels":["Thu","Fri","Sat","Sun"]}"#,
        ],
        tips: "The numbers to plot go in points (2–64 numbers), or in series for up to 5 lines or bar groups of the \
               same length, each {name?, points, color?}; named series get a legend. labels gives one x label per point, \
               drawn under it. y_min and y_max fix the axis (by default it is rounded from the data; bars start at 0); \
               unit is added to the axis numbers. values: true writes each number at its point or bar; it is a switch, \
               not the data. style is line (default), area or bars; height small, medium (default) or large; grid: false \
               hides the grid lines. color colours points' line or bars (with series, give each series its color).",
    },
    WidgetDoc {
        kind: "tiles",
        purpose: "2–7 equal columns side by side: a week's forecast, rooms, teams",
        examples: &[
            r#"{"type":"tiles","tiles":[{"label":"Mon","icon":"sun","value":"63°","detail":"46°"},{"label":"Tue","icon":"rain","value":"58°","detail":"44°","color":"info"},{"label":"Wed","icon":"cloud","value":"60°","detail":"45°"}]}"#,
        ],
        tips: "Each tile is {label, icon?, value?, detail?, color?}. Seven tiles need a full-width card (span 4).",
    },
    WidgetDoc {
        kind: "agenda",
        purpose: "events in time order: a day's calendar, a schedule",
        examples: &[
            r#"{"type":"agenda","events":[{"time":"9:30","end":"10:00","title":"Standup","state":"past"},{"time":"11:00","title":"Design review","detail":"Room 4","state":"now","color":"accent"},{"time":"2:00 PM","title":"Dentist","state":"next"}]}"#,
        ],
        tips: "events holds 1–12 {time, end?, title, detail?, state?, color?}; time is written as it should read \
               (\"9:30\", \"All day\"). state past is dimmed, now is highlighted, next is marked; work it out from the \
               current time.",
    },
    WidgetDoc {
        kind: "gauge",
        purpose: "a ring filled from min to max: battery, humidity, a score",
        examples: &[r#"{"type":"gauge","label":"Humidity","value":64,"unit":"%","color":"info"}"#,
            r#"{"type":"gauge","label":"Air quality","value":42,"min":0,"max":300,"color":"good"}"#],
        tips: "min defaults to 0 and max to 100.",
    },
    WidgetDoc {
        kind: "progress",
        purpose: "a bar showing how far along something is",
        examples: &[r#"{"type":"progress","label":"Download","value":0.62}"#, r#"{"type":"progress","label":"Chapters read","value":7,"max":12,"color":"good"}"#],
        tips: "value goes from 0 to max, and max defaults to 1 (so 0.62 is 62%).",
    },
    WidgetDoc {
        kind: "chips",
        purpose: "short tags in a row: dietary labels, categories, statuses",
        examples: &[r#"{"type":"chips","chips":["Vegetarian",{"text":"30 min","color":"info"},{"text":"Spicy","color":"danger"}]}"#],
        tips: "1–8 chips, each a string or {text, color?}.",
    },
    WidgetDoc {
        kind: "countdown",
        purpose: "a clock counting down on screen",
        examples: &[r#"{"type":"countdown","label":"Tea","seconds":300}"#],
        tips: "It only shows the time left and makes no sound; for an alarm use timer_set (the timer also shows on screen).",
    },
    WidgetDoc {
        kind: "clock",
        purpose: "the current time",
        examples: &[r#"{"type":"clock","date":false}"#],
        tips: "date (default true) shows the date under it.",
    },
    WidgetDoc {
        kind: "icon",
        purpose: "a symbol with an optional caption",
        examples: &[r#"{"type":"icon","name":"rain","label":"Bring an umbrella","align":"center","color":"info"}"#],
        tips: "name is one of the icons listed here.",
    },
    WidgetDoc {
        kind: "qr",
        purpose: "a QR code to scan with a phone",
        examples: &[r#"{"type":"qr","payload":"https://example.com/recipe","label":"Scan for the recipe"}"#],
        tips: "payload is up to 256 bytes (a URL, Wi-Fi details, text).",
    },
    WidgetDoc {
        kind: "button",
        purpose: "a tap that does something",
        examples: &[
            r#"{"type":"button","label":"Show tomorrow","action":{"say":"What's the weather tomorrow?"}}"#,
            r#"{"type":"button","label":"Start a 5 minute timer","action":{"tool":"timer_set","args":{"seconds":300,"label":"break"}}}"#,
        ],
        tips: "action {say} acts as if the user said the text to you; action {tool, args} calls that tool directly, \
               with no reply from you.",
    },
    WidgetDoc {
        kind: "toggle",
        purpose: "an on/off switch",
        examples: &[r#"{"type":"toggle","label":"Kitchen light","on":false,"action":{"tool":"home__set_light","args":{"room":"kitchen"},"value_arg":"on"}}"#],
        tips: "on is its state now. With action {tool, args, value_arg}, the new state (true or false) is passed to \
               the tool as the argument named by value_arg (here an MCP server's light tool gets {room, on}).",
    },
    WidgetDoc {
        kind: "slider",
        purpose: "a value to drag between min and max",
        examples: &[r#"{"type":"slider","label":"Volume","value":40,"min":0,"max":100,"action":{"tool":"set_volume","value_arg":"level"}}"#],
        tips: "min defaults to 0 and max to 100. With action {tool, args?, value_arg}, the value is passed as the \
               argument named by value_arg.",
    },
    WidgetDoc {
        kind: "divider",
        purpose: "a line between widgets, with an optional caption",
        examples: &[r#"{"type":"divider","label":"Tomorrow"}"#],
        tips: "",
    },
];

/// Whole `ui_show` calls: what to show for a request, and a rearrangement of it. Each fills
/// its slots (the tests lay every one out), and gives positions, which [`example_scene`] drops
/// when the device places cards itself.
pub const SCENES: &[(&str, &str)] = &[
    (
        "Weather now and the week: small cards across the top, tiles below",
        r#"{"title":"Weather","cards":[{"span":1,"rows":2,"col":1,"row":1,"widgets":[{"type":"stat","label":"Now","value":61,"unit":"°F","color":"warn"}]},{"span":1,"rows":2,"col":2,"row":1,"widgets":[{"type":"stat","label":"Rain tonight","value":70,"unit":"%","color":"info"}]},{"span":2,"rows":2,"col":3,"row":1,"widgets":[{"type":"icon","name":"sun","label":"Sunny until 4"}]},{"span":4,"rows":4,"col":1,"row":3,"title":"This week","widgets":[{"type":"tiles","tiles":[{"label":"Mon","icon":"sun","value":"63°","detail":"46°"},{"label":"Tue","icon":"rain","value":"58°","detail":"44°"},{"label":"Wed","icon":"cloud","value":"60°","detail":"45°"},{"label":"Thu","icon":"sun","value":"66°","detail":"48°"}]}]}]}"#,
    ),
    (
        "Two charts side by side, each a half-width card a screen tall",
        r#"{"title":"Energy","cards":[{"span":2,"rows":6,"col":1,"row":1,"title":"Solar (kWh)","widgets":[{"type":"chart","style":"bars","points":[12,15,9,14],"labels":["Mon","Tue","Wed","Thu"],"values":true,"color":"good"}]},{"span":2,"rows":6,"col":3,"row":1,"title":"Grid (kWh)","widgets":[{"type":"chart","style":"line","points":[8,6,11,7],"labels":["Mon","Tue","Wed","Thu"],"color":"warn"}]}]}"#,
    ),
    (
        "The same charts stacked full width, grid on top (\"put the grid one on top\"): two rows-3 cards fill the screen",
        r#"{"title":"Energy","cards":[{"span":4,"rows":3,"col":1,"row":1,"title":"Grid (kWh)","widgets":[{"type":"chart","style":"line","points":[8,6,11,7],"labels":["Mon","Tue","Wed","Thu"],"color":"warn"}]},{"span":4,"rows":3,"col":1,"row":4,"title":"Solar (kWh)","widgets":[{"type":"chart","style":"bars","points":[12,15,9,14],"labels":["Mon","Tue","Wed","Thu"],"values":true,"color":"good"}]}]}"#,
    ),
    (
        "A tall card beside two stacked ones",
        r#"{"title":"Today","cards":[{"span":2,"rows":6,"col":1,"row":1,"title":"Agenda","widgets":[{"type":"agenda","events":[{"time":"8:00","title":"Gym","state":"past"},{"time":"9:30","title":"Standup","detail":"Room 2","state":"now"},{"time":"11:00","title":"Design review","detail":"Room 4","state":"next"},{"time":"1:00 PM","title":"Lunch with Sam"},{"time":"3:00 PM","title":"Dentist","detail":"Dr. Lee"},{"time":"6:30 PM","title":"Swim practice"}]}]},{"span":2,"rows":3,"col":3,"row":1,"title":"Outside","widgets":[{"type":"stat","label":"Now","value":61,"unit":"°F","trend":"up"}]},{"span":2,"rows":3,"col":3,"row":4,"title":"Rain (%)","widgets":[{"type":"chart","style":"bars","points":[10,30,70,40],"labels":["2p","4p","6p","8p"],"y_min":0,"y_max":100,"color":"info"}]}]}"#,
    ),
    (
        "More than a screen: the table below the first screen scrolls (rows left out: as tall as it needs)",
        r#"{"title":"Sales","cards":[{"span":2,"rows":2,"col":1,"row":1,"widgets":[{"type":"stat","label":"Today","value":"1,240","unit":"$"}]},{"span":2,"rows":2,"col":3,"row":1,"widgets":[{"type":"stat","label":"This month","value":"31,902","unit":"$","trend":"up","color":"good"}]},{"span":4,"rows":4,"col":1,"row":3,"title":"By day","widgets":[{"type":"chart","unit":"$","style":"area","points":[980,1410,1120,1650,1240],"labels":["Mon","Tue","Wed","Thu","Fri"]}]},{"span":4,"col":1,"row":7,"title":"Largest orders","widgets":[{"type":"table","columns":[{"label":"Customer"},{"label":"Total"}],"rows":[["Rivera Bakery","$412"],["Hilltop Cafe","$298"],["Lakeside Deli","$276"]]}]}]}"#,
    ),
];

/// A scene example as the model should write it: without `col` and `row` when the device
/// places cards itself.
pub fn example_scene(json: &str, placing: Placing) -> String {
    match placing {
        Placing::Positions => json.to_owned(),
        Placing::Automatic => {
            let mut value: Value = serde_json::from_str(json).expect("examples parse");
            for card in value["cards"].as_array_mut().into_iter().flatten() {
                if let Some(card) = card.as_object_mut() {
                    card.remove("col");
                    card.remove("row");
                }
            }
            value.to_string()
        }
    }
}

/// Heights of every widget kind, worked out by the scene layout itself.
fn widget_heights() -> String {
    let h = |json: &str, span: u8| -> u32 {
        let widget: super::Widget = serde_json::from_str(json).expect("sizing examples parse");
        preferred_height(&widget, span)
    };
    let per_line = |span: u8| (content_width(span) as f32 / (18.0 * 0.55)).floor() as u32;
    let line = |size: f32| layout::line_height(size);
    format!(
        "text {} a line ({} small, {} large, {} huge), about {} characters a line at span 1, {} at span 2, {} at span 4; \
         stat {} ({} with points); list {} an item ({} with a detail); table {} a row and {} for a header (a long cell wraps: {} \
         a line more); chart: its plot, plus {} for a label, {} for x labels and {} a legend row (names wrap onto more rows); progress {}; countdown {}; \
         icon {}; qr {} ({} with a label); button {}; toggle {}; slider {}; tiles {} with icons and details; agenda {} an \
         event ({} with a detail) and {} between; gauge {} ({} at span 1); chips {} a row; divider {}; clock {} (with the \
         date; big digits at span 2 or more: {})",
        line(18.0),
        line(14.0),
        line(24.0),
        line(32.0),
        per_line(1),
        per_line(2),
        per_line(4),
        h(r#"{"type":"stat","label":"A","value":1}"#, 2),
        h(r#"{"type":"stat","label":"A","value":1,"points":[1,2]}"#, 2),
        h(r#"{"type":"list","items":["a"]}"#, 2),
        h(r#"{"type":"list","items":[{"text":"a","detail":"b"}]}"#, 2),
        h(r#"{"type":"table","rows":[["a","b"]]}"#, 2),
        h(r#"{"type":"table","columns":[{"label":"A"}],"rows":[["a"]]}"#, 2) - h(r#"{"type":"table","rows":[["a","b"]]}"#, 2),
        line(18.0),
        h(r#"{"type":"chart","label":"A","points":[1,2],"height":"small"}"#, 2) - 72,
        h(r#"{"type":"chart","points":[1,2],"labels":["a","b"],"height":"small"}"#, 2) - 72,
        h(r#"{"type":"chart","series":[{"name":"A","points":[1,2]}],"height":"small"}"#, 2) - 72,
        h(r#"{"type":"progress","value":0.5}"#, 2),
        h(r#"{"type":"countdown","label":"A","seconds":60}"#, 2),
        h(r#"{"type":"icon","name":"sun"}"#, 2),
        h(r#"{"type":"qr","payload":"a"}"#, 2),
        h(r#"{"type":"qr","payload":"a","label":"A"}"#, 2),
        h(r#"{"type":"button","label":"A","action":{"say":"a"}}"#, 2),
        h(r#"{"type":"toggle","label":"A","on":false}"#, 2),
        h(r#"{"type":"slider","label":"A","value":1}"#, 2),
        h(r#"{"type":"tiles","tiles":[{"label":"A","icon":"sun","value":"1","detail":"b"},{"label":"B","icon":"sun","value":"2","detail":"c"}]}"#, 4),
        h(r#"{"type":"agenda","events":[{"time":"9:00","title":"A"}]}"#, 2),
        h(r#"{"type":"agenda","events":[{"time":"9:00","title":"A","detail":"b"}]}"#, 2),
        10,
        h(r#"{"type":"gauge","label":"A","value":1}"#, 2),
        h(r#"{"type":"gauge","label":"A","value":1}"#, 1),
        h(r#"{"type":"chips","chips":["a"]}"#, 2),
        h(r#"{"type":"divider"}"#, 2),
        h(r#"{"type":"clock"}"#, 1),
        h(r#"{"type":"clock"}"#, 2),
    )
}

/// How the grid works, with every size the model needs to plan a scene that fits.
pub fn layout_guide(placing: Placing) -> String {
    let heights: Vec<String> = (1..=SCREEN_ROWS).map(|r| card_height(r).to_string()).collect();
    let inside: Vec<String> = (1..=SCREEN_ROWS).map(|r| content_height(r, false).to_string()).collect();
    let placing_text = match placing {
        Placing::Positions => format!(
            "Put a card at col (1–{COLUMNS}) and row (1–{MAX_ROWS}), counted from 1 at the top left; cards can't overlap or run past \
             column {COLUMNS}. A card without col and row goes in the first free spot that fits, in order (give only col, or only \
             row, to keep it in that column or row)."
        ),
        Placing::Automatic => "Cards go in the order given, each in the first free spot that fits, row by row from the top left \
             (a tall card on the left leaves room beside it for shorter ones)."
            .to_owned(),
    };
    format!(
        "Layout: the screen is a grid of {COLUMNS} columns × {SCREEN_ROWS} rows of slots, each about {COLUMN_WIDTH} × {ROW_HEIGHT} \
         pixels with {GAP} between; rows past {SCREEN_ROWS} scroll. A card covers span columns (1–{COLUMNS}, default {COLUMNS}) and \
         rows rows (1–{MAX_ROWS}). {placing_text} Leave rows out to make a card as tall as its widgets need. A card whose \
         widgets don't fit its rows is refused, saying what it needs. The ui_show result maps where every card went and \
         which slots are free; ui_layout shows the same for what's on screen now. At most {MAX_CARDS} cards and {MAX_WIDGETS} widgets.\n\
         \n\
         Sizes, in pixels: a card of rows 1–{SCREEN_ROWS} is {} tall, and its widgets get {} of that ({} less with a \
         title), with {SPACING} between widgets. Widgets: {}. Charts and the clock grow to fill a card whose rows are \
         given (a chart's plot at least {MIN_PLOT}); with rows left out, a chart's height is small 72, medium 120 \
         (default) or large 180.\n\
         \n\
         Where widgets go: charts, tables, tiles and agendas need span 2 or more (span 4 for more than 8 chart labels or \
         5 or more tiles). A one-row card holds one line: body or small text, chips or a divider. A stat needs rows 2 \
         (3 with a title); a chart rows 3; a gauge rows 3 at span 1 and 4 wider; the clock rows 3 (4 for its big digits).",
        heights.join(", "),
        inside.join(", "),
        TITLE + SPACING,
        widget_heights(),
    )
}

/// The `ui_show` tool's description. `custom_colors`: whether `#rrggbb` colours are drawn.
/// The `ui_show` tool's description. `custom_colors`: whether `#rrggbb` colours are drawn;
/// `placing`: whether the model gives cards positions.
pub fn ui_show_description(custom_colors: bool, placing: Placing) -> String {
    let tones: Vec<String> = Tone::ALL
        .iter()
        .map(|&t| {
            let hue = match t {
                Tone::Accent => "the theme's teal",
                Tone::Good => "green",
                Tone::Warn => "amber",
                Tone::Danger => "red",
                Tone::Info => "blue",
                Tone::Neutral => "grey",
            };
            format!("{} ({hue})", t.name())
        })
        .collect();
    let icons: Vec<String> =
        IconName::ALL.iter().map(|n| serde_json::to_value(n).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()).collect();
    let mut out = format!(
        "Show cards on the screen: text, numbers, lists, tables, charts, tiles, agendas, gauges, countdowns, QR codes, \
         buttons. Each call replaces the whole scene you showed before; it stays until the user taps Home (or you \
         replace or clear it), so later questions can refer to it. Keep the spoken reply short when the screen holds \
         the details.\n\
         \n\
         {}\n\
         \n\
         To change what's shown — rearrange, resize, restyle, reorder, add or remove cards — call ui_show again with \
         the whole new scene: start from the scene on screen (in your instructions, or your last ui_show), copy its \
         data, and change spans, rows, positions, order or styles. ui_update only changes fields of one widget that has an \
         id. If a live program keeps the cards on screen, change it with live_edit instead.\n\
         \n\
         Colours: color takes a theme tone: {}{}. Tones read well in the dark and light themes. Leave color out \
         for the default look.\n\
         \n\
         keep: shown (default) stays until Home; home makes the scene the idle home screen (it survives restarts; \
         only when the user asks for that).\n\
         \n\
         The result is \"shown\" and the map of the grid, sometimes with notes on how it was drawn (labels thinned out, \
         points cut off by y_min/y_max, tiles cramped, empty rows); fix those with another ui_show if they matter. No \
         need to check the result with screen_look.\n\
         \n\
         Write each object's fields in the order the examples use (type first, then the fields in the order \
         listed in the schema): a field written out of that order can be dropped.\n\
         \n\
         Widgets (each is an object with type and that kind's fields; id is optional, a-z 0-9 _ -, for \
         ui_update):\n",
        layout_guide(placing),
        tones.join(", "),
        if custom_colors { " or #rrggbb" } else { " (custom #rrggbb colours are off in the settings and show as the nearest tone)" },
    );
    for doc in WIDGETS {
        out.push_str(&format!("- {}: {}.", doc.kind, doc.purpose));
        if !doc.tips.is_empty() {
            out.push(' ');
            out.push_str(doc.tips);
        }
        if doc.kind == "icon" {
            out.push_str(&format!(" Icons: {}.", icons.join(", ")));
        }
        out.push_str(" e.g. ");
        out.push_str(&doc.examples.join(" or "));
        out.push('\n');
    }
    out.push_str("\nWhole scenes:\n");
    for (what, scene) in SCENES {
        out.push_str(&format!("- {what}: {}\n", example_scene(scene, placing)));
    }
    out.push_str(
        "\nCommon mistakes: too few rows for a card's widgets (add up their heights first); stacking cards that \
         each fill a screen when two fit on one; putting a chart's numbers anywhere but points or series; numbers as \
         table cells (write \"63°\"); more than 12 table rows or 20 list items (show the most relevant); a span-1 card \
         for a chart or table; a card title that repeats its only widget's label; showing a scene and then calling \
         screen_look to check it.",
    );
    out
}

/// The `ui_update` tool's description.
pub const UI_UPDATE_DESCRIPTION: &str = "Change some fields of one widget on screen that was shown with an id, \
keeping everything else: the scene you showed (or the home screen). Each field given replaces that field whole \
(send the full new items or points, not just the change); a widget's type and id can't change. Use it for small \
changes: a figure, a list's items, a chart's points. To move, resize or restyle cards, call ui_show with the whole \
scene instead. Examples: {\"id\": \"groceries\", \"fields\": {\"items\": [\"Milk\", \"Eggs\", \"Butter\"]}}; \
{\"id\": \"outside\", \"fields\": {\"value\": 17, \"trend\": \"up\"}}; {\"id\": \"steps\", \"fields\": {\"points\": [3, 5, 2, 6], \
\"labels\": [\"Mon\", \"Tue\", \"Wed\", \"Thu\"]}}.";

/// Added to a `ui_show` error: how the widget at the error's path is written (or a scene, when
/// the error isn't about one widget), so the next try has a pattern to follow.
pub fn error_help(scene: &Value, error: &str) -> String {
    if is_layout_error(error) {
        return layout_guide(Placing::Positions).split("\n\n").skip(1).collect::<Vec<_>>().join(" ");
    }
    let kind = widget_at(error).and_then(|(c, w)| scene.pointer(&format!("/cards/{c}/widgets/{w}/type"))?.as_str());
    match kind.and_then(|k| WIDGETS.iter().find(|d| d.kind == k)) {
        Some(doc) => format!("A {} is written like {}. {}", doc.kind, doc.examples.join(" or "), doc.tips),
        None if widget_at(error).is_some() => {
            let kinds: Vec<&str> = WIDGETS.iter().map(|d| d.kind).collect();
            format!("type must be one of: {}. e.g. {}", kinds.join(", "), WIDGETS[0].examples[0])
        }
        None => format!("A whole scene looks like {}", SCENES[1].1),
    }
}

/// The error is about where cards go or how tall they are (not one widget's fields).
fn is_layout_error(error: &str) -> bool {
    ["its widgets need", "overlaps", "runs past", "no free spot", "charts: "].iter().any(|m| error.contains(m))
}

/// The card and widget indexes an error starts with: `cards[1].widgets[0]: ...`.
fn widget_at(error: &str) -> Option<(usize, usize)> {
    let rest = error.strip_prefix("cards[")?;
    let (card, rest) = rest.split_once(']')?;
    let rest = rest.strip_prefix(".widgets[")?;
    let (widget, _) = rest.split_once(']')?;
    Some((card.parse().ok()?, widget.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::super::Scene;
    use super::*;

    #[test]
    fn every_widget_kind_is_documented_with_examples_that_parse() {
        let schema = super::super::schema(false, Placing::Positions);
        let kinds = schema.pointer("/properties/cards/items/properties/widgets/items/properties/type/enum").unwrap();
        let kinds: Vec<&str> = kinds.as_array().unwrap().iter().map(|k| k.as_str().unwrap()).collect();
        for kind in &kinds {
            assert!(WIDGETS.iter().any(|d| d.kind == *kind), "{kind} has no documentation");
        }
        for doc in WIDGETS {
            assert!(kinds.contains(&doc.kind), "{} isn't a widget kind", doc.kind);
            assert!(!doc.examples.is_empty());
            for example in doc.examples {
                let widget: Value = serde_json::from_str(example).unwrap_or_else(|e| panic!("{example}: {e}"));
                assert_eq!(widget["type"], doc.kind, "{example}");
                let scene = serde_json::json!({ "cards": [{ "span": 4, "widgets": [widget] }] }).to_string();
                let scene = Scene::parse(&scene).unwrap_or_else(|e| panic!("{example}: {e}"));
                assert!(scene.notes(false).is_empty(), "{example}: {:?}", scene.notes(false));
            }
        }
    }

    /// Fails unless the keys of `value` (and of the objects in it) come in the order of the
    /// schema's properties: servers that hold arguments to the schema keep that order, and the
    /// model copies the examples' order.
    fn assert_schema_order(value: &Value, schema: &Value, at: &str) {
        match value {
            Value::Object(map) => {
                let branch = schema["anyOf"].as_array().and_then(|b| b.iter().find(|b| b["type"] == "object"));
                let schema = branch.unwrap_or(schema);
                // A free-form object (a tool's args) has no order to keep.
                let Some(properties) = schema["properties"].as_object() else {
                    assert_eq!(schema["type"], "object", "{at}: not an object in the schema");
                    return;
                };
                let order: Vec<&String> = properties.keys().collect();
                let mut last = 0;
                for (key, field) in map {
                    let index = order.iter().position(|k| *k == key).unwrap_or_else(|| panic!("{at}.{key}: not in the schema"));
                    assert!(index >= last, "{at}: {key} comes before {} in the schema", order[last]);
                    last = index;
                    assert_schema_order(field, &properties[key], &format!("{at}.{key}"));
                }
            }
            Value::Array(items) if schema["items"].is_object() => {
                for (i, item) in items.iter().enumerate() {
                    if item.is_object() {
                        assert_schema_order(item, &schema["items"], &format!("{at}[{i}]"));
                    }
                }
            }
            _ => {}
        }
    }

    #[test]
    fn the_examples_follow_the_schemas_order() {
        let schema = super::super::schema(true, Placing::Positions);
        let widget = schema.pointer("/properties/cards/items/properties/widgets/items").unwrap();
        assert_eq!(widget["properties"].as_object().unwrap().keys().next().map(String::as_str), Some("type"));
        for doc in WIDGETS {
            for example in doc.examples {
                assert_schema_order(&serde_json::from_str(example).unwrap(), widget, doc.kind);
            }
        }
        for (what, scene) in SCENES {
            assert_schema_order(&serde_json::from_str(scene).unwrap(), &schema, what);
        }
    }

    #[test]
    fn the_whole_scenes_parse_and_draw_cleanly() {
        for (what, json) in SCENES {
            let scene = Scene::parse(json).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert!(scene.notes(false).is_empty(), "{what}: {:?}", scene.notes(false));
            // Without positions they still fit, and the first screen is used the same way.
            let automatic = Scene::parse(&example_scene(json, Placing::Automatic)).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_eq!(automatic.layout(), scene.layout(), "{what}: placed differently without positions");
        }
        assert!(SCENES[1].1.contains("chart"), "the error help's scene shows charts");
    }

    #[test]
    fn the_description_covers_every_kind() {
        let text = ui_show_description(false, Placing::Positions);
        for doc in WIDGETS {
            assert!(text.contains(&format!("- {}:", doc.kind)));
        }
        assert!(text.contains("\"sun\"") || text.contains("sun,"), "icon names are listed");
        assert!(!text.contains("or #rrggbb."));
        assert!(ui_show_description(true, Placing::Positions).contains("or #rrggbb"));
        let automatic = ui_show_description(false, Placing::Automatic);
        assert!(!automatic.contains("\"col\":") && text.contains("\"col\":"), "positions only when the model places cards");
        // It goes with every request: thorough (the grid's sizes are what let a scene fit the first
        // time), within reason.
        assert!((6_000..15_000).contains(&text.len()), "{} bytes", text.len());
    }

    #[test]
    fn errors_get_the_failing_widgets_examples() {
        let scene = serde_json::json!({ "cards": [{ "widgets": [{ "type": "text", "text": "x" }, { "type": "chart", "values": true }] }] });
        let error = Scene::parse(&scene.to_string()).unwrap_err();
        assert!(error.starts_with("cards[0].widgets[1]"), "{error}");
        let help = error_help(&scene, &error);
        assert!(help.starts_with("A chart is written like") && help.contains("\"points\":[3,5,2]"), "{help}");
        let unknown = serde_json::json!({ "cards": [{ "widgets": [{ "type": "graph" }] }] });
        let error = Scene::parse(&unknown.to_string()).unwrap_err();
        assert!(error_help(&unknown, &error).starts_with("type must be one of"), "{error}");
        assert!(error_help(&serde_json::json!({}), "cards: must have 1–8 cards").starts_with("A whole scene"));
    }
}
