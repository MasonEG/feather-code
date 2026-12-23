//! Emoji catalog, `:shortcode:` expansion, emoji-safe grapheme clustering, and
//! a lightweight searchable FLTK emoji picker modal (zero extra dependencies, zero `app::channel`).

use crate::{paint, Theme};
use fltk::prelude::*;
use fltk::{
    app, draw,
    enums::{Align, CallbackTrigger, Color, Event, Font, FrameType, Key},
    frame::Frame,
    group::Group,
    input::Input,
    valuator::{Scrollbar, ScrollbarType},
    window::Window,
};
use std::{borrow::Cow, cell::RefCell, rc::Rc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Smileys,
    Gestures,
    Dev,
    Symbols,
    Objects,
    Nature,
}

impl Category {
    const ALL: &[(&'static str, Option<Category>)] = &[
        ("All", None),
        ("Smileys", Some(Category::Smileys)),
        ("Gestures", Some(Category::Gestures)),
        ("Dev & Work", Some(Category::Dev)),
        ("Symbols", Some(Category::Symbols)),
        ("Objects", Some(Category::Objects)),
        ("Nature", Some(Category::Nature)),
    ];
}

#[derive(Clone, Copy, Debug)]
pub struct EmojiEntry {
    pub glyph: &'static str,
    pub shortcode: &'static str,
    pub keywords: &'static str,
    pub category: Category,
}

use Category::*;

pub const CATALOG: &[EmojiEntry] = &[
    // --- Smileys & Emotion ---
    EmojiEntry {
        glyph: "😀",
        shortcode: "grinning",
        keywords: "smile happy face grin",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😃",
        shortcode: "smiley",
        keywords: "smile happy joy",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😄",
        shortcode: "smile",
        keywords: "happy joy laugh",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😁",
        shortcode: "grin",
        keywords: "happy teeth smile",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😆",
        shortcode: "laughing",
        keywords: "haha lol happy",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😅",
        shortcode: "sweat_smile",
        keywords: "nervous relief phew",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "🤣",
        shortcode: "rofl",
        keywords: "laughing lol floor",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😂",
        shortcode: "joy",
        keywords: "tears laugh lol funny",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "🙂",
        shortcode: "slightly_smiling_face",
        keywords: "smile ok fine",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "🙃",
        shortcode: "upside_down_face",
        keywords: "sarcasm silly ironic",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😉",
        shortcode: "wink",
        keywords: "flirt playful",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😊",
        shortcode: "blush",
        keywords: "happy warm thanks",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😇",
        shortcode: "innocent",
        keywords: "angel halo good",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "🥰",
        shortcode: "smiling_face_with_three_hearts",
        keywords: "love adore",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😍",
        shortcode: "heart_eyes",
        keywords: "love awesome",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "🤩",
        shortcode: "star_struck",
        keywords: "wow amazed excited",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😎",
        shortcode: "sunglasses",
        keywords: "cool awesome shades",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "🤓",
        shortcode: "nerd_face",
        keywords: "geek glasses smart code",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "🧐",
        shortcode: "monocle_face",
        keywords: "inspect examine investigate",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "🤔",
        shortcode: "thinking",
        keywords: "hmm wonder ponder question",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "🤨",
        shortcode: "raised_eyebrow",
        keywords: "skeptical doubt sus",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😐",
        shortcode: "neutral_face",
        keywords: "meh blank",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😑",
        shortcode: "expressionless",
        keywords: "blank deadpan",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "🙄",
        shortcode: "roll_eyes",
        keywords: "annoyed whatever",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😬",
        shortcode: "grimacing",
        keywords: "awkward yikes",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😌",
        shortcode: "relieved",
        keywords: "calm phew",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😴",
        shortcode: "sleeping",
        keywords: "tired zzz nap",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "🤯",
        shortcode: "exploding_head",
        keywords: "mind blown shocked wow",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😮",
        shortcode: "open_mouth",
        keywords: "surprised oh",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😲",
        shortcode: "astonished",
        keywords: "shocked wow",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😳",
        shortcode: "flushed",
        keywords: "embarrassed surprised",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "🥺",
        shortcode: "pleading_face",
        keywords: "please puppy eyes",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😢",
        shortcode: "cry",
        keywords: "sad tear",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😭",
        shortcode: "sob",
        keywords: "crying sad tears",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😤",
        shortcode: "triumph",
        keywords: "frustrated determined hmph",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😠",
        shortcode: "angry",
        keywords: "mad annoyed",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😡",
        shortcode: "rage",
        keywords: "furious mad angry",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "😱",
        shortcode: "scream",
        keywords: "panic horror omg",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "🫠",
        shortcode: "melting_face",
        keywords: "melt embarrassed hot",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "🫡",
        shortcode: "saluting_face",
        keywords: "salute yes sir aye",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "🥳",
        shortcode: "partying_face",
        keywords: "celebrate party birthday",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "💀",
        shortcode: "skull",
        keywords: "dead rip",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "👻",
        shortcode: "ghost",
        keywords: "spooky boo",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "🤖",
        shortcode: "robot",
        keywords: "bot ai agent automation",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "👾",
        shortcode: "alien_monster",
        keywords: "game retro pixel",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "❤️",
        shortcode: "heart",
        keywords: "love red like",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "🧡",
        shortcode: "orange_heart",
        keywords: "love orange",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "💛",
        shortcode: "yellow_heart",
        keywords: "love yellow",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "💚",
        shortcode: "green_heart",
        keywords: "love green",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "💙",
        shortcode: "blue_heart",
        keywords: "love blue",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "💜",
        shortcode: "purple_heart",
        keywords: "love purple",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "💔",
        shortcode: "broken_heart",
        keywords: "sad heartbreak",
        category: Smileys,
    },
    EmojiEntry {
        glyph: "💯",
        shortcode: "100",
        keywords: "perfect score agree hundred",
        category: Smileys,
    },
    // --- Gestures & People ---
    EmojiEntry {
        glyph: "👍",
        shortcode: "thumbsup",
        keywords: "+1 approve yes ok good lgtm",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "👎",
        shortcode: "thumbsdown",
        keywords: "-1 disapprove no bad",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "👌",
        shortcode: "ok_hand",
        keywords: "perfect fine okay",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "✌️",
        shortcode: "v",
        keywords: "peace victory two",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "🤞",
        shortcode: "crossed_fingers",
        keywords: "luck hope fingers",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "👋",
        shortcode: "wave",
        keywords: "hello hi bye hey",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "🙌",
        shortcode: "raised_hands",
        keywords: "hooray celebrate yay",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "👏",
        shortcode: "clap",
        keywords: "applause bravo congrats",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "🤝",
        shortcode: "handshake",
        keywords: "deal agree partner",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "🙏",
        shortcode: "pray",
        keywords: "please thanks appreciate",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "💪",
        shortcode: "muscle",
        keywords: "strong flex power",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "👀",
        shortcode: "eyes",
        keywords: "look watch review looking",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "🧠",
        shortcode: "brain",
        keywords: "smart think ai intelligence",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "👉",
        shortcode: "point_right",
        keywords: "arrow next here",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "👈",
        shortcode: "point_left",
        keywords: "arrow back",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "👆",
        shortcode: "point_up",
        keywords: "above up",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "👇",
        shortcode: "point_down",
        keywords: "below down",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "🤷",
        shortcode: "shrug",
        keywords: "dunno idk whatever",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "🤦",
        shortcode: "facepalm",
        keywords: "doh oops mistake",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "👨‍💻",
        shortcode: "technologist",
        keywords: "developer coder engineer programming",
        category: Gestures,
    },
    EmojiEntry {
        glyph: "👩‍💻",
        shortcode: "woman_technologist",
        keywords: "developer coder engineer programming",
        category: Gestures,
    },
    // --- Dev, Engineering & Work ---
    EmojiEntry {
        glyph: "🚀",
        shortcode: "rocket",
        keywords: "launch ship deploy fast release",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🔥",
        shortcode: "fire",
        keywords: "hot lit awesome blazing",
        category: Dev,
    },
    EmojiEntry {
        glyph: "✨",
        shortcode: "sparkles",
        keywords: "new feature magic clean shine",
        category: Dev,
    },
    EmojiEntry {
        glyph: "⚡",
        shortcode: "zap",
        keywords: "fast lightning speed performance",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🐛",
        shortcode: "bug",
        keywords: "issue defect fix error debug",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🛠️",
        shortcode: "hammer_and_wrench",
        keywords: "tools build repair fix",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🔧",
        shortcode: "wrench",
        keywords: "config fix setting tool",
        category: Dev,
    },
    EmojiEntry {
        glyph: "⚙️",
        shortcode: "gear",
        keywords: "settings config engine system",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🧪",
        shortcode: "test_tube",
        keywords: "test experiment qa spec",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🔬",
        shortcode: "microscope",
        keywords: "analyze debug inspect deep",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🔍",
        shortcode: "mag",
        keywords: "search find grep lookup",
        category: Dev,
    },
    EmojiEntry {
        glyph: "📦",
        shortcode: "package",
        keywords: "crate bundle release dep build",
        category: Dev,
    },
    EmojiEntry {
        glyph: "📁",
        shortcode: "file_folder",
        keywords: "directory dir path",
        category: Dev,
    },
    EmojiEntry {
        glyph: "📂",
        shortcode: "open_file_folder",
        keywords: "directory open dir",
        category: Dev,
    },
    EmojiEntry {
        glyph: "📄",
        shortcode: "page_facing_up",
        keywords: "file doc document",
        category: Dev,
    },
    EmojiEntry {
        glyph: "📝",
        shortcode: "memo",
        keywords: "note write docs edit",
        category: Dev,
    },
    EmojiEntry {
        glyph: "📋",
        shortcode: "clipboard",
        keywords: "copy paste checklist plan",
        category: Dev,
    },
    EmojiEntry {
        glyph: "📌",
        shortcode: "pushpin",
        keywords: "pin important anchor",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🔖",
        shortcode: "bookmark",
        keywords: "tag version release save",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🔗",
        shortcode: "link",
        keywords: "url chain reference",
        category: Dev,
    },
    EmojiEntry {
        glyph: "💻",
        shortcode: "computer",
        keywords: "laptop code dev terminal",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🖥️",
        shortcode: "desktop_computer",
        keywords: "screen monitor desktop",
        category: Dev,
    },
    EmojiEntry {
        glyph: "⌨️",
        shortcode: "keyboard",
        keywords: "type input shortcut",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🗄️",
        shortcode: "file_cabinet",
        keywords: "database storage archive",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🌐",
        shortcode: "globe_with_meridians",
        keywords: "web internet network api http",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🔒",
        shortcode: "lock",
        keywords: "security private auth secret",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🔓",
        shortcode: "unlock",
        keywords: "open access unsecure",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🔑",
        shortcode: "key",
        keywords: "api token auth password secret",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🛡️",
        shortcode: "shield",
        keywords: "security protect guard trust",
        category: Dev,
    },
    EmojiEntry {
        glyph: "📊",
        shortcode: "bar_chart",
        keywords: "metrics analytics stats data",
        category: Dev,
    },
    EmojiEntry {
        glyph: "📈",
        shortcode: "chart_with_upwards_trend",
        keywords: "growth perf up",
        category: Dev,
    },
    EmojiEntry {
        glyph: "📉",
        shortcode: "chart_with_downwards_trend",
        keywords: "drop memory down",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🧭",
        shortcode: "compass",
        keywords: "navigate guide explore",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🧱",
        shortcode: "bricks",
        keywords: "infra architecture foundation",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🧩",
        shortcode: "jigsaw",
        keywords: "plugin extension module puzzle",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🪶",
        shortcode: "feather",
        keywords: "lightweight fast feather-code",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🦀",
        shortcode: "crab",
        keywords: "rust ferris",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🐳",
        shortcode: "whale",
        keywords: "docker container",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🐙",
        shortcode: "octopus",
        keywords: "git github",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🧹",
        shortcode: "broom",
        keywords: "cleanup refactor tidy lint",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🗑️",
        shortcode: "wastebasket",
        keywords: "delete trash remove",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🚧",
        shortcode: "construction",
        keywords: "wip work in progress",
        category: Dev,
    },
    EmojiEntry {
        glyph: "🏁",
        shortcode: "checkered_flag",
        keywords: "finish done complete race",
        category: Dev,
    },
    // --- Symbols & Status ---
    EmojiEntry {
        glyph: "✅",
        shortcode: "white_check_mark",
        keywords: "check done pass success ok yes",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "☑️",
        shortcode: "ballot_box_with_check",
        keywords: "checked task done",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "❌",
        shortcode: "x",
        keywords: "cross fail error no wrong",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "⚠️",
        shortcode: "warning",
        keywords: "caution alert warn",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "🚨",
        shortcode: "rotating_light",
        keywords: "alert urgent siren error",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "🛑",
        shortcode: "stop_sign",
        keywords: "halt block stop",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "⛔",
        shortcode: "no_entry",
        keywords: "blocked forbidden deny",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "🚫",
        shortcode: "no_entry_sign",
        keywords: "prohibited ban disabled",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "ℹ️",
        shortcode: "information_source",
        keywords: "info note details",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "❓",
        shortcode: "question",
        keywords: "ask help unsure",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "❗",
        shortcode: "exclamation",
        keywords: "important alert bang",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "💡",
        shortcode: "bulb",
        keywords: "idea tip insight light",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "🎯",
        shortcode: "dart",
        keywords: "target goal bullseye focus",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "⭐",
        shortcode: "star",
        keywords: "favorite rating highlight",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "🌟",
        shortcode: "star2",
        keywords: "glow shiny awesome",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "🟢",
        shortcode: "green_circle",
        keywords: "ok online active pass",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "🟡",
        shortcode: "yellow_circle",
        keywords: "warn pending idle",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "🔴",
        shortcode: "red_circle",
        keywords: "error fail offline stop",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "🔵",
        shortcode: "blue_circle",
        keywords: "info status blue",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "🟣",
        shortcode: "purple_circle",
        keywords: "purple dot",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "⚪",
        shortcode: "white_circle",
        keywords: "neutral empty",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "➕",
        shortcode: "heavy_plus_sign",
        keywords: "add plus new",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "➖",
        shortcode: "heavy_minus_sign",
        keywords: "remove minus sub",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "🔄",
        shortcode: "arrows_counterclockwise",
        keywords: "refresh reload sync retry",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "♻️",
        shortcode: "recycle",
        keywords: "refactor reuse clean",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "➡️",
        shortcode: "arrow_right",
        keywords: "next forward right",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "⬅️",
        shortcode: "arrow_left",
        keywords: "back prev left",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "⬆️",
        shortcode: "arrow_up",
        keywords: "up upgrade",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "⬇️",
        shortcode: "arrow_down",
        keywords: "down download",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "💬",
        shortcode: "speech_balloon",
        keywords: "chat comment message talk",
        category: Symbols,
    },
    EmojiEntry {
        glyph: "💭",
        shortcode: "thought_balloon",
        keywords: "think idea",
        category: Symbols,
    },
    // --- Objects & Celebration ---
    EmojiEntry {
        glyph: "🎉",
        shortcode: "tada",
        keywords: "party celebrate hooray release",
        category: Objects,
    },
    EmojiEntry {
        glyph: "🎊",
        shortcode: "confetti_ball",
        keywords: "celebrate party",
        category: Objects,
    },
    EmojiEntry {
        glyph: "🏆",
        shortcode: "trophy",
        keywords: "win award champion",
        category: Objects,
    },
    EmojiEntry {
        glyph: "🥇",
        shortcode: "first_place_medal",
        keywords: "gold winner 1st",
        category: Objects,
    },
    EmojiEntry {
        glyph: "🎁",
        shortcode: "gift",
        keywords: "present surprise",
        category: Objects,
    },
    EmojiEntry {
        glyph: "☕",
        shortcode: "coffee",
        keywords: "cafe break morning espresso",
        category: Objects,
    },
    EmojiEntry {
        glyph: "🍵",
        shortcode: "tea",
        keywords: "matcha green drink",
        category: Objects,
    },
    EmojiEntry {
        glyph: "🍕",
        shortcode: "pizza",
        keywords: "food lunch",
        category: Objects,
    },
    EmojiEntry {
        glyph: "🍔",
        shortcode: "hamburger",
        keywords: "food burger",
        category: Objects,
    },
    EmojiEntry {
        glyph: "🍰",
        shortcode: "cake",
        keywords: "dessert birthday sweet",
        category: Objects,
    },
    EmojiEntry {
        glyph: "📚",
        shortcode: "books",
        keywords: "docs library read study",
        category: Objects,
    },
    EmojiEntry {
        glyph: "📖",
        shortcode: "book",
        keywords: "read guide manual",
        category: Objects,
    },
    EmojiEntry {
        glyph: "⏱️",
        shortcode: "stopwatch",
        keywords: "timer benchmark speed",
        category: Objects,
    },
    EmojiEntry {
        glyph: "⏳",
        shortcode: "hourglass_flowing_sand",
        keywords: "wait loading time",
        category: Objects,
    },
    EmojiEntry {
        glyph: "⏰",
        shortcode: "alarm_clock",
        keywords: "schedule reminder time",
        category: Objects,
    },
    EmojiEntry {
        glyph: "📅",
        shortcode: "date",
        keywords: "calendar schedule",
        category: Objects,
    },
    EmojiEntry {
        glyph: "🔔",
        shortcode: "bell",
        keywords: "notify notification alert",
        category: Objects,
    },
    EmojiEntry {
        glyph: "📣",
        shortcode: "mega",
        keywords: "announce megaphone broadcast",
        category: Objects,
    },
    EmojiEntry {
        glyph: "🎨",
        shortcode: "art",
        keywords: "design theme ui color paint",
        category: Objects,
    },
    EmojiEntry {
        glyph: "🎵",
        shortcode: "musical_note",
        keywords: "music audio song",
        category: Objects,
    },
    EmojiEntry {
        glyph: "📷",
        shortcode: "camera",
        keywords: "photo screenshot image",
        category: Objects,
    },
    EmojiEntry {
        glyph: "💰",
        shortcode: "moneybag",
        keywords: "cost budget price",
        category: Objects,
    },
    EmojiEntry {
        glyph: "💎",
        shortcode: "gem",
        keywords: "diamond ruby precious",
        category: Objects,
    },
    // --- Nature & Weather ---
    EmojiEntry {
        glyph: "☀️",
        shortcode: "sunny",
        keywords: "sun light bright day",
        category: Nature,
    },
    EmojiEntry {
        glyph: "🌙",
        shortcode: "crescent_moon",
        keywords: "night dark mode moon",
        category: Nature,
    },
    EmojiEntry {
        glyph: "🌈",
        shortcode: "rainbow",
        keywords: "color pride",
        category: Nature,
    },
    EmojiEntry {
        glyph: "☁️",
        shortcode: "cloud",
        keywords: "weather server cloud",
        category: Nature,
    },
    EmojiEntry {
        glyph: "❄️",
        shortcode: "snowflake",
        keywords: "cold freeze winter",
        category: Nature,
    },
    EmojiEntry {
        glyph: "🌊",
        shortcode: "ocean",
        keywords: "wave water sea",
        category: Nature,
    },
    EmojiEntry {
        glyph: "🌱",
        shortcode: "seedling",
        keywords: "grow sprout new start",
        category: Nature,
    },
    EmojiEntry {
        glyph: "🌲",
        shortcode: "evergreen_tree",
        keywords: "tree forest nature",
        category: Nature,
    },
    EmojiEntry {
        glyph: "🍀",
        shortcode: "four_leaf_clover",
        keywords: "luck lucky green",
        category: Nature,
    },
    EmojiEntry {
        glyph: "🌸",
        shortcode: "cherry_blossom",
        keywords: "flower spring sakura",
        category: Nature,
    },
    EmojiEntry {
        glyph: "🐶",
        shortcode: "dog",
        keywords: "puppy pet",
        category: Nature,
    },
    EmojiEntry {
        glyph: "🐱",
        shortcode: "cat",
        keywords: "kitty pet",
        category: Nature,
    },
    EmojiEntry {
        glyph: "🦊",
        shortcode: "fox_face",
        keywords: "fox animal",
        category: Nature,
    },
    EmojiEntry {
        glyph: "🦉",
        shortcode: "owl",
        keywords: "wise night bird",
        category: Nature,
    },
    EmojiEntry {
        glyph: "🐝",
        shortcode: "bee",
        keywords: "busy honey insect",
        category: Nature,
    },
    EmojiEntry {
        glyph: "🦋",
        shortcode: "butterfly",
        keywords: "pretty insect",
        category: Nature,
    },
    EmojiEntry {
        glyph: "🌍",
        shortcode: "earth_africa",
        keywords: "world planet globe",
        category: Nature,
    },
];

/// Common aliases that map to canonical catalog entries.
const ALIASES: &[(&str, &str)] = &[
    ("+1", "👍"),
    ("-1", "👎"),
    ("thumbs_up", "👍"),
    ("thumbs_down", "👎"),
    ("check", "✅"),
    ("checkmark", "✅"),
    ("heavy_check_mark", "✔️"),
    ("cross_mark", "❌"),
    ("warn", "⚠️"),
    ("info", "ℹ️"),
    ("shipit", "🚀"),
    ("party", "🎉"),
    ("celebrate", "🎉"),
    ("mindblown", "🤯"),
    ("idea", "💡"),
    ("rust", "🦀"),
    ("docker", "🐳"),
    ("search", "🔍"),
    ("pin", "📌"),
    ("tools", "🛠️"),
    ("settings", "⚙️"),
    ("test", "🧪"),
    ("trash", "🗑️"),
    ("wip", "🚧"),
    ("lgtm", "👍"),
    ("red_heart", "❤️"),
    ("ok", "👌"),
    ("hi", "👋"),
    ("bye", "👋"),
    ("thanks", "🙏"),
    ("sun", "☀️"),
    ("moon", "🌙"),
    ("plus", "➕"),
    ("minus", "➖"),
    ("refresh", "🔄"),
];

/// Looks up a `:shortcode:` name (without surrounding colons, case-insensitive).
pub fn lookup_shortcode(name: &str) -> Option<&'static str> {
    if name.is_empty() || name.len() > 40 {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    if let Some(e) = CATALOG.iter().find(|e| e.shortcode == lower) {
        return Some(e.glyph);
    }
    ALIASES
        .iter()
        .find(|(alias, _)| *alias == lower)
        .map(|(_, g)| *g)
}

fn is_shortcode_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-')
}

/// Expands `:shortcode:` tokens into Unicode emojis in prose text while leaving
/// identifiers (`foo:bar:baz`, `std::fmt`), timestamps (`12:30:00`), and unknown codes intact.
pub fn expand_shortcodes(text: &str) -> Cow<'_, str> {
    if !text.as_bytes().contains(&b':') {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut out: Option<String> = None;
    let mut last_copied = 0usize;
    let mut i = 0usize;

    while i < len {
        if bytes[i] == b':' {
            let prev_ok = i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b':'
                    || bytes[i - 1] == b'_');
            if prev_ok {
                let start = i + 1;
                let mut end = start;
                while end < len && end - start <= 40 && is_shortcode_char(bytes[end]) {
                    end += 1;
                }
                if end > start && end < len && bytes[end] == b':' {
                    let next_ok = end + 1 == len
                        || !(bytes[end + 1].is_ascii_alphanumeric() || bytes[end + 1] == b'_');
                    if next_ok {
                        if let Some(glyph) = lookup_shortcode(&text[start..end]) {
                            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                            buf.push_str(&text[last_copied..i]);
                            buf.push_str(glyph);
                            last_copied = end + 1;
                            i = end + 1;
                            continue;
                        }
                    }
                }
            }
        }
        i += 1;
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&text[last_copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(text),
    }
}

/// Detects an incomplete `:query` shortcode immediately before `cursor` (byte offset) in the composer.
/// Returns `Some((start_byte, end_byte, query))` if found so the emoji picker can pre-filter and replace it.
pub fn extract_colon_token(text: &str, cursor: usize) -> Option<(usize, usize, String)> {
    let cursor = cursor.min(text.len());
    if !text.is_char_boundary(cursor) {
        return None;
    }
    let before = &text[..cursor];
    let bytes = before.as_bytes();
    let mut i = cursor;
    while i > 0 && is_shortcode_char(bytes[i - 1]) {
        i -= 1;
    }
    if i == 0 || bytes[i - 1] != b':' {
        return None;
    }
    let colon_idx = i - 1;
    if colon_idx > 0
        && (bytes[colon_idx - 1].is_ascii_alphanumeric()
            || bytes[colon_idx - 1] == b':'
            || bytes[colon_idx - 1] == b'_')
    {
        return None;
    }
    let query = &text[i..cursor];
    if query.len() > 32 {
        return None;
    }
    Some((colon_idx, cursor, query.to_string()))
}

// ---------------------------------------------------------------------------
// Zero-dependency emoji-safe grapheme cluster iterator
// ---------------------------------------------------------------------------

fn is_regional_indicator(c: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
}

fn is_skin_tone_modifier(c: char) -> bool {
    ('\u{1F3FB}'..='\u{1F3FF}').contains(&c)
}

fn is_variation_selector(c: char) -> bool {
    matches!(c, '\u{FE0E}' | '\u{FE0F}')
}

fn is_combining_or_tag(c: char) -> bool {
    matches!(c,
        '\u{0300}'..='\u{036F}'
        | '\u{1AB0}'..='\u{1AFF}'
        | '\u{1DC0}'..='\u{1DFF}'
        | '\u{20D0}'..='\u{20FF}'
        | '\u{FE20}'..='\u{FE2F}'
        | '\u{E0020}'..='\u{E007F}'
    )
}

/// Iterator over emoji-safe grapheme clusters in a UTF-8 string slice.
/// Keeps ZWJ sequences (`👨‍💻`), skin-tone modifiers (`👍🏽`), variation selectors (`❤️`, `⚠️`),
/// keycap sequences (`1️⃣`), regional indicator flag pairs (`🇺🇸`), and combining marks intact.
pub struct Clusters<'a> {
    rest: &'a str,
}

pub fn clusters(s: &str) -> Clusters<'_> {
    Clusters { rest: s }
}

impl<'a> Iterator for Clusters<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        let mut iter = self.rest.char_indices();
        let (_, first) = iter.next()?;
        let mut end = first.len_utf8();

        // Regional indicator flag pairs (e.g. 🇺🇸 = U+1F1FA U+1F1F8).
        if is_regional_indicator(first) {
            if let Some((_, second)) = iter.next() {
                if is_regional_indicator(second) {
                    end += second.len_utf8();
                }
            }
            let (chunk, tail) = self.rest.split_at(end);
            self.rest = tail;
            return Some(chunk);
        }

        // Consume trailing variation selectors, skin tone modifiers, combining/keycap/tag chars,
        // and ZWJ-linked emoji continuations.
        let mut peek = iter.peekable();
        while let Some(&(_, next_ch)) = peek.peek() {
            if next_ch == '\u{200D}' {
                // Zero-Width Joiner: include ZWJ and the following scalar (if any), then keep extending.
                peek.next();
                end += next_ch.len_utf8();
                if let Some((_, joined)) = peek.next() {
                    end += joined.len_utf8();
                }
            } else if is_variation_selector(next_ch)
                || is_skin_tone_modifier(next_ch)
                || is_combining_or_tag(next_ch)
            {
                peek.next();
                end += next_ch.len_utf8();
            } else {
                break;
            }
        }

        let (chunk, tail) = self.rest.split_at(end);
        self.rest = tail;
        Some(chunk)
    }
}

// ---------------------------------------------------------------------------
// Searchable Emoji Picker Modal
// ---------------------------------------------------------------------------

pub fn matches_emoji_query(entry: &EmojiEntry, query: &str) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return true;
    }
    let lower_code = entry.shortcode.to_ascii_lowercase();
    let lower_kw = entry.keywords.to_ascii_lowercase();
    q.split_whitespace().all(|tok| {
        let t = tok.trim_matches(':').to_ascii_lowercase();
        t.is_empty() || entry.glyph == tok || lower_code.contains(&t) || lower_kw.contains(&t)
    })
}

/// Opens a compact, searchable, category-filterable visual emoji grid anchored near `anchor`
/// (`(screen_x, screen_y, width, height)`). Returns the selected Unicode emoji glyph, or `None`.
pub fn pick_emoji(
    anchor: Option<(i32, i32, i32, i32)>,
    initial_query: &str,
    theme: &Theme,
) -> Option<&'static str> {
    const COLS: usize = 8;
    const CELL: i32 = 46;
    const VISIBLE_ROWS: usize = 5;

    let pad = 10;
    let search_h = (theme.size + 15).max(28);
    let pills_h = (theme.size + 11).max(24);
    let sb_w = paint::scrollbar_size(theme);
    let grid_w = COLS as i32 * CELL + 8;
    let grid_h = VISIBLE_ROWS as i32 * CELL + 8;
    let preview_h = (theme.size * 2 + 16).max(40);
    let win_w = pad * 2 + grid_w + sb_w;
    let win_h = pad + search_h + 8 + pills_h + 8 + grid_h + 8 + preview_h + pad;

    Group::set_current(None::<&Group>);
    let mut win = Window::new(0, 0, win_w, win_h, "Insert emoji");
    if let Some((ax, ay, _aw, ah)) = anchor {
        let (sx, sy, sw, sh) = app::screen_work_area(app::screen_num(ax, ay));
        let px = (ax - win_w + 32).clamp(sx + 8, (sx + sw - win_w - 8).max(sx + 8));
        let above_y = ay - win_h - 4;
        let py = if above_y >= sy + 8 {
            above_y
        } else {
            (ay + ah + 4).clamp(sy + 8, (sy + sh - win_h - 8).max(sy + 8))
        };
        win.set_pos(px, py);
    } else {
        win = win.center_screen();
    }
    win.make_modal(true);
    win.set_color(theme.color("panel"));

    let inner_w = win_w - pad * 2;
    let count_w = 72;
    let mut search = Input::new(pad, pad, (inner_w - count_w - 6).max(140), search_h, None);
    search.set_frame(FrameType::ThinDownBox);
    search.set_color(theme.color("field"));
    search.set_text_color(theme.color("field_fg"));
    search.set_cursor_color(theme.color("cursor"));
    search.set_text_size((theme.size - 1).max(11));
    search.set_tooltip("Search emojis by name, shortcode, or keyword");
    search.set_trigger(CallbackTrigger::Changed);
    search.set_value(initial_query);

    let mut count_lbl = Frame::new(pad + inner_w - count_w, pad, count_w, search_h, None);
    count_lbl.set_align(Align::Right | Align::Inside | Align::Clip);
    count_lbl.set_label_size((theme.size - 2).max(10));
    count_lbl.set_label_color(theme.color("dim"));

    let pills_y = pad + search_h + 8;
    let mut pills = Frame::new(pad, pills_y, inner_w, pills_h, None);
    pills.set_frame(FrameType::NoBox);

    let grid_y = pills_y + pills_h + 8;
    let mut grid = Frame::new(pad, grid_y, grid_w, grid_h, None);
    grid.set_frame(FrameType::NoBox);

    let mut sb = Scrollbar::new(pad + grid_w, grid_y, sb_w, grid_h, None);
    sb.set_type(ScrollbarType::Vertical);
    sb.set_color(theme.color("panel"));
    sb.set_selection_color(theme.color("button"));
    sb.set_linesize(1);

    let prev_y = grid_y + grid_h + 8;
    let mut preview = Frame::new(pad, prev_y, inner_w, preview_h, None);
    preview.set_frame(FrameType::NoBox);

    win.end();

    struct PickerState {
        cat_idx: usize,
        hover_cat: Option<usize>,
        shown: Vec<&'static EmojiEntry>,
        selected: usize,
        hovered: Option<usize>,
        scroll_row: usize,
        chosen: Option<&'static str>,
    }
    let state = Rc::new(RefCell::new(PickerState {
        cat_idx: 0,
        hover_cat: None,
        shown: Vec::new(),
        selected: 0,
        hovered: None,
        scroll_row: 0,
        chosen: None,
    }));

    let pill_rects = |total_w: i32, font_sz: i32| -> Vec<(i32, i32)> {
        let gap = 4;
        let labels = [
            "All", "Smileys", "Hands", "Dev", "Symbols", "Objects", "Nature",
        ];
        let mut widths: Vec<i32> = labels
            .iter()
            .map(|l| paint::measure_text(l, Font::Helvetica, font_sz) + 12)
            .collect();
        let sum: i32 = widths.iter().sum::<i32>() + gap * (labels.len() as i32 - 1);
        if sum > total_w && !widths.is_empty() {
            let each = ((total_w - gap * (labels.len() as i32 - 1)) / labels.len() as i32).max(28);
            widths.fill(each);
        }
        let mut out = Vec::with_capacity(widths.len());
        let mut cur_x = 0;
        for w in widths {
            out.push((cur_x, w));
            cur_x += w + gap;
        }
        out
    };

    let sync_scrollbar = |shown_len: usize, scroll_row: usize, sb: &mut Scrollbar| {
        let total_rows = shown_len.div_ceil(COLS);
        if total_rows > VISIBLE_ROWS {
            sb.scroll_value(scroll_row as i32, VISIBLE_ROWS as i32, 0, total_rows as i32);
            sb.activate();
        } else {
            sb.scroll_value(0, VISIBLE_ROWS as i32, 0, VISIBLE_ROWS as i32);
            sb.deactivate();
        }
    };

    let populate = move |query: &str,
                         st: &Rc<RefCell<PickerState>>,
                         sb: &mut Scrollbar,
                         count_lbl: &mut Frame| {
        let mut s = st.borrow_mut();
        let cat_filter = Category::ALL.get(s.cat_idx).and_then(|(_, c)| *c);
        s.shown.clear();
        for entry in CATALOG {
            if let Some(wanted) = cat_filter {
                if entry.category != wanted {
                    continue;
                }
            }
            if matches_emoji_query(entry, query) {
                s.shown.push(entry);
            }
        }
        s.selected = 0;
        s.hovered = None;
        s.scroll_row = 0;
        let shown_len = s.shown.len();
        let scroll_row = s.scroll_row;
        drop(s);
        count_lbl.set_label(&format!("{shown_len} shown"));
        sync_scrollbar(shown_len, scroll_row, sb);
    };

    populate(initial_query, &state, &mut sb, &mut count_lbl);

    // Draw category pill tabs
    {
        let st = state.clone();
        let t = theme.clone();
        let font_sz = (theme.size - 2).max(10);
        let rects = pill_rects(inner_w, font_sz);
        pills.draw(move |f| {
            let (fx, fy, fw, fh) = (f.x(), f.y(), f.w(), f.h());
            draw::draw_rect_fill(fx, fy, fw, fh, t.color("panel"));
            let s = st.borrow();
            let labels = [
                "All", "Smileys", "Hands", "Dev", "Symbols", "Objects", "Nature",
            ];
            for (idx, ((rx, rw), lbl)) in rects.iter().zip(labels.iter()).enumerate() {
                let active = s.cat_idx == idx;
                let hover = s.hover_cat == Some(idx);
                let fill = if active {
                    t.color("accent_bg")
                } else if hover {
                    t.color("section")
                } else {
                    t.color("button")
                };
                let stroke = if active { fill } else { t.color("outline") };
                paint::surface(fx + *rx, fy, *rw, fh, fill, stroke, t.radius.max(3));
                draw::set_font(
                    if active {
                        Font::HelveticaBold
                    } else {
                        Font::Helvetica
                    },
                    font_sz,
                );
                paint::label(
                    lbl,
                    fx + *rx + 2,
                    fy,
                    (*rw - 4).max(8),
                    fh,
                    t.color(if active { "accent_fg" } else { "text" }),
                    Align::Center,
                );
            }
        });
    }
    // Category pill click & hover
    {
        let st = state.clone();
        let mut sb_ref = sb.clone();
        let mut count_ref = count_lbl.clone();
        let mut grid_ref = grid.clone();
        let mut prev_ref = preview.clone();
        let search_ref = search.clone();
        let font_sz = (theme.size - 2).max(10);
        let rects = pill_rects(inner_w, font_sz);
        pills.handle(move |f, ev| {
            let (mx, _my) = app::event_coords();
            let rel_x = mx - f.x();
            let hit = rects
                .iter()
                .position(|(rx, rw)| rel_x >= *rx && rel_x < *rx + *rw);
            match ev {
                Event::Enter | Event::Move => {
                    let changed = {
                        let mut s = st.borrow_mut();
                        if s.hover_cat != hit {
                            s.hover_cat = hit;
                            true
                        } else {
                            false
                        }
                    };
                    if changed {
                        f.redraw();
                    }
                    true
                }
                Event::Leave => {
                    st.borrow_mut().hover_cat = None;
                    f.redraw();
                    true
                }
                Event::Push => {
                    if let Some(idx) = hit {
                        st.borrow_mut().cat_idx = idx;
                        populate(&search_ref.value(), &st, &mut sb_ref, &mut count_ref);
                        f.redraw();
                        grid_ref.redraw();
                        prev_ref.redraw();
                    }
                    true
                }
                _ => false,
            }
        });
    }

    // Draw visual emoji tile grid
    {
        let st = state.clone();
        let t = theme.clone();
        grid.draw(move |f| {
            let (fx, fy, fw, fh) = (f.x(), f.y(), f.w(), f.h());
            paint::surface(
                fx,
                fy,
                fw,
                fh,
                t.color("field"),
                t.color("outline"),
                t.radius,
            );
            draw::push_clip(fx + 2, fy + 2, fw - 4, fh - 4);
            let s = st.borrow();
            if s.shown.is_empty() {
                draw::set_font(Font::Helvetica, (t.size - 1).max(11));
                paint::label(
                    "No matching emojis",
                    fx,
                    fy,
                    fw,
                    fh,
                    t.color("dim"),
                    Align::Center,
                );
            } else {
                let start_idx = s.scroll_row * COLS;
                let end_idx = (start_idx + VISIBLE_ROWS * COLS).min(s.shown.len());
                let glyph_sz = (t.size + 9).clamp(20, 26);
                draw::set_font(Font::Helvetica, glyph_sz);
                for idx in start_idx..end_idx {
                    let rel = idx - start_idx;
                    let col = (rel % COLS) as i32;
                    let row = (rel / COLS) as i32;
                    let cx = fx + 4 + col * CELL;
                    let cy = fy + 4 + row * CELL;
                    let is_sel = idx == s.selected;
                    let is_hov = s.hovered == Some(idx);
                    if is_sel || is_hov {
                        let fill = if is_sel {
                            t.color("sel_bg")
                        } else {
                            Color::color_average(t.color("field"), t.color("accent"), 0.85)
                        };
                        let stroke = if is_sel {
                            t.color("ring")
                        } else {
                            t.color("outline")
                        };
                        paint::surface(
                            cx + 2,
                            cy + 2,
                            CELL - 4,
                            CELL - 4,
                            fill,
                            stroke,
                            t.radius.max(4),
                        );
                    }
                    paint::label(
                        s.shown[idx].glyph,
                        cx,
                        cy,
                        CELL,
                        CELL,
                        t.color(if is_sel { "sel_fg" } else { "field_fg" }),
                        Align::Center,
                    );
                }
            }
            draw::pop_clip();
        });
    }

    // Grid hover, click & wheel
    {
        let st = state.clone();
        let mut sb_ref = sb.clone();
        let mut prev_ref = preview.clone();
        let mut win_ref = win.clone();
        grid.handle(move |f, ev| {
            let (mx, my) = app::event_coords();
            let hit = {
                let s = st.borrow();
                let rx = mx - (f.x() + 4);
                let ry = my - (f.y() + 4);
                if rx >= 0 && ry >= 0 && rx < COLS as i32 * CELL && ry < VISIBLE_ROWS as i32 * CELL
                {
                    let col = (rx / CELL) as usize;
                    let row = (ry / CELL) as usize;
                    let idx = (s.scroll_row + row) * COLS + col;
                    (idx < s.shown.len()).then_some(idx)
                } else {
                    None
                }
            };
            match ev {
                Event::Enter | Event::Move => {
                    let changed = {
                        let mut s = st.borrow_mut();
                        if s.hovered != hit {
                            s.hovered = hit;
                            true
                        } else {
                            false
                        }
                    };
                    if changed {
                        f.redraw();
                        prev_ref.redraw();
                    }
                    true
                }
                Event::Leave => {
                    st.borrow_mut().hovered = None;
                    f.redraw();
                    prev_ref.redraw();
                    true
                }
                Event::Push if app::event_button() == 1 => {
                    if let Some(idx) = hit {
                        let mut s = st.borrow_mut();
                        if let Some(entry) = s.shown.get(idx) {
                            s.chosen = Some(entry.glyph);
                            win_ref.hide();
                        }
                    }
                    true
                }
                Event::MouseWheel => {
                    let dy = app::event_dy_value();
                    let mut s = st.borrow_mut();
                    let max_row = s.shown.len().div_ceil(COLS).saturating_sub(VISIBLE_ROWS);
                    s.scroll_row = s.scroll_row.saturating_add_signed(dy as isize).min(max_row);
                    let (shown_len, scroll_row) = (s.shown.len(), s.scroll_row);
                    drop(s);
                    sync_scrollbar(shown_len, scroll_row, &mut sb_ref);
                    f.redraw();
                    true
                }
                _ => false,
            }
        });
    }

    // Native Scrollbar callback
    {
        let st = state.clone();
        let mut grid_ref = grid.clone();
        sb.set_callback(move |sbar| {
            let mut s = st.borrow_mut();
            let max_row = s.shown.len().div_ceil(COLS).saturating_sub(VISIBLE_ROWS);
            s.scroll_row = (sbar.value().max(0.0) as usize).min(max_row);
            drop(s);
            grid_ref.redraw();
        });
    }

    // Bottom preview card (large glyph + :shortcode: + keywords)
    {
        let st = state.clone();
        let t = theme.clone();
        preview.draw(move |f| {
            let (fx, fy, fw, fh) = (f.x(), f.y(), f.w(), f.h());
            paint::surface(fx, fy, fw, fh, t.color("bg"), t.color("outline"), t.radius);
            let s = st.borrow();
            let active = s
                .hovered
                .and_then(|i| s.shown.get(i))
                .or_else(|| s.shown.get(s.selected))
                .copied();
            if let Some(entry) = active {
                draw::set_font(Font::Helvetica, (t.size + 11).clamp(22, 28));
                paint::label(
                    entry.glyph,
                    fx + 6,
                    fy,
                    40,
                    fh,
                    t.color("text"),
                    Align::Center,
                );

                let text_x = fx + 50;
                let text_w = (fw - 58).max(40);
                draw::set_font(Font::HelveticaBold, (t.size - 1).max(11));
                let code = format!(":{}:", entry.shortcode);
                paint::label(
                    &paint::truncate(&code, text_w),
                    text_x,
                    fy + 3,
                    text_w,
                    fh / 2,
                    t.color("heading"),
                    Align::Left,
                );
                draw::set_font(Font::Helvetica, (t.size - 2).max(10));
                paint::label(
                    &paint::truncate(entry.keywords, text_w),
                    text_x,
                    fy + fh / 2 - 1,
                    text_w,
                    fh / 2,
                    t.color("dim"),
                    Align::Left,
                );
            } else {
                draw::set_font(Font::Helvetica, (t.size - 2).max(10));
                paint::label(
                    "Type to search · Arrows to move · Enter or click to insert · Esc cancel",
                    fx + 10,
                    fy,
                    fw - 20,
                    fh,
                    t.color("dim"),
                    Align::Left,
                );
            }
        });
    }

    // Live search filtering
    {
        let st = state.clone();
        let mut sb_ref = sb.clone();
        let mut count_ref = count_lbl.clone();
        let mut grid_ref = grid.clone();
        let mut prev_ref = preview.clone();
        search.set_callback(move |inp| {
            populate(&inp.value(), &st, &mut sb_ref, &mut count_ref);
            grid_ref.redraw();
            prev_ref.redraw();
        });
    }

    // Keyboard navigation from search box
    {
        let st = state.clone();
        let mut sb_ref = sb.clone();
        let mut grid_ref = grid.clone();
        let mut prev_ref = preview.clone();
        let mut win_ref = win.clone();
        search.handle(move |_inp, ev| {
            if ev == Event::KeyDown {
                match app::event_key() {
                    Key::Escape => {
                        win_ref.hide();
                        return true;
                    }
                    Key::Enter | Key::KPEnter => {
                        let mut s = st.borrow_mut();
                        if let Some(entry) = s.shown.get(s.selected).copied() {
                            s.chosen = Some(entry.glyph);
                        }
                        win_ref.hide();
                        return true;
                    }
                    Key::Down | Key::Up | Key::Left | Key::Right | Key::PageDown | Key::PageUp => {
                        let mut s = st.borrow_mut();
                        let len = s.shown.len();
                        if len > 0 {
                            let delta: isize = match app::event_key() {
                                Key::Right => 1,
                                Key::Left => -1,
                                Key::Down => COLS as isize,
                                Key::Up => -(COLS as isize),
                                Key::PageDown => (COLS * VISIBLE_ROWS) as isize,
                                Key::PageUp => -((COLS * VISIBLE_ROWS) as isize),
                                _ => 0,
                            };
                            let next =
                                (s.selected as isize + delta).clamp(0, (len - 1) as isize) as usize;
                            s.selected = next;
                            s.hovered = None;
                            let row = next / COLS;
                            if row < s.scroll_row {
                                s.scroll_row = row;
                            } else if row >= s.scroll_row + VISIBLE_ROWS {
                                s.scroll_row = row + 1 - VISIBLE_ROWS;
                            }
                            let (shown_len, scroll_row) = (s.shown.len(), s.scroll_row);
                            drop(s);
                            sync_scrollbar(shown_len, scroll_row, &mut sb_ref);
                            grid_ref.redraw();
                            prev_ref.redraw();
                        }
                        return true;
                    }
                    _ => {}
                }
            }
            false
        });
    }

    win.set_callback(|w| w.hide());
    {
        let st = state.clone();
        win.handle(move |w, ev| {
            if ev == Event::KeyDown {
                match app::event_key() {
                    Key::Escape => {
                        w.hide();
                        return true;
                    }
                    Key::Enter | Key::KPEnter => {
                        let mut s = st.borrow_mut();
                        if let Some(entry) = s.shown.get(s.selected).copied() {
                            s.chosen = Some(entry.glyph);
                        }
                        w.hide();
                        return true;
                    }
                    _ => {}
                }
            }
            false
        });
    }

    win.show();
    win.wait_for_expose();
    search.take_focus().ok();
    while win.shown() {
        app::wait();
    }
    let out = state.borrow().chosen;
    app::delete_widget(win);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcode_lookup_and_aliases() {
        assert_eq!(lookup_shortcode("rocket"), Some("🚀"));
        assert_eq!(lookup_shortcode("ROCKET"), Some("🚀"));
        assert_eq!(lookup_shortcode("+1"), Some("👍"));
        assert_eq!(lookup_shortcode("thumbsup"), Some("👍"));
        assert_eq!(lookup_shortcode("check"), Some("✅"));
        assert_eq!(lookup_shortcode("nonexistent_code"), None);
    }

    #[test]
    fn expand_shortcodes_preserves_code_colons_and_timestamps() {
        assert_eq!(
            expand_shortcodes("Ship it :rocket: :+1:!"),
            "Ship it 🚀 👍!"
        );
        assert_eq!(
            expand_shortcodes("Build passed :check: (:sparkles: clean)"),
            "Build passed ✅ (✨ clean)"
        );
        // Never touch Rust/C++ paths, timestamps, or unknown tokens
        assert_eq!(expand_shortcodes("std::fmt::Display"), "std::fmt::Display");
        assert_eq!(expand_shortcodes("at 12:30:00 today"), "at 12:30:00 today");
        assert_eq!(
            expand_shortcodes("foo:rocket:bar :unknown:"),
            "foo:rocket:bar :unknown:"
        );
    }

    #[test]
    fn clusters_keep_zwj_skin_tones_flags_and_variation_selectors_intact() {
        let items: Vec<&str> = clusters("a👨‍💻b👍🏽🇺🇸❤️1️⃣").collect();
        assert_eq!(items, vec!["a", "👨‍💻", "b", "👍🏽", "🇺🇸", "❤️", "1️⃣"]);
    }

    #[test]
    fn extract_colon_token_detects_composer_prefix() {
        assert_eq!(
            extract_colon_token("hello :rock", 11),
            Some((6, 11, "rock".into()))
        );
        assert_eq!(extract_colon_token(":", 1), Some((0, 1, "".into())));
        // Do not trigger inside Rust path `std::fmt`
        assert_eq!(extract_colon_token("std::fmt", 8), None);
        assert_eq!(extract_colon_token("foo:bar", 7), None);
    }

    #[test]
    fn search_matches_shortcode_keywords_and_glyph() {
        let rocket = CATALOG.iter().find(|e| e.shortcode == "rocket").unwrap();
        assert!(matches_emoji_query(rocket, "ship fast"));
        assert!(matches_emoji_query(rocket, ":rocket:"));
        assert!(matches_emoji_query(rocket, "🚀"));
        assert!(!matches_emoji_query(rocket, "coffee"));
    }
}
