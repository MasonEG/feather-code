//! Small one-color file-type icons drawn beside file links.

use crate::icons;
use fltk::enums::Color;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileKind {
    Rust,
    Python,
    JavaScript,
    TypeScript,
    React,
    Go,
    C,
    Java,
    Ruby,
    Php,
    Swift,
    Html,
    Css,
    Json,
    Config,
    Shell,
    Sql,
    Markdown,
    Text,
    Pdf,
    Sheet,
    Image,
    Media,
    Archive,
    Lock,
    Git,
    Docker,
    Folder,
    File,
}

impl FileKind {
    /// Classifies a path by its file name, then by its extension.
    pub fn of(path: &str) -> Self {
        if path.ends_with(['/', '\\']) {
            return Self::Folder;
        }
        let name = path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(path)
            .to_ascii_lowercase();
        match name.as_str() {
            "dockerfile"
            | "containerfile"
            | ".dockerignore"
            | "docker-compose.yml"
            | "docker-compose.yaml"
            | "compose.yml"
            | "compose.yaml" => return Self::Docker,
            "makefile" | "gnumakefile" | "justfile" | "cmakelists.txt" | ".editorconfig"
            | ".npmrc" => return Self::Config,
            ".gitignore" | ".gitattributes" | ".gitmodules" | ".gitconfig" | ".gitkeep" => {
                return Self::Git
            }
            "package-lock.json" | "pnpm-lock.yaml" | "go.sum" => return Self::Lock,
            "gemfile" | "rakefile" => return Self::Ruby,
            "readme" | "license" | "copying" | "changelog" => return Self::Text,
            ".bashrc" | ".bash_profile" | ".zshrc" | ".profile" => return Self::Shell,
            _ => {}
        }
        if name.starts_with("dockerfile.") {
            return Self::Docker;
        }
        if name == ".env" || name.starts_with(".env.") {
            return Self::Config;
        }
        let Some((_, ext)) = name.rsplit_once('.') else {
            return Self::File;
        };
        match ext {
            "rs" => Self::Rust,
            "py" | "pyi" | "pyw" | "ipynb" => Self::Python,
            "js" | "mjs" | "cjs" => Self::JavaScript,
            "ts" | "mts" | "cts" => Self::TypeScript,
            "jsx" | "tsx" => Self::React,
            "go" => Self::Go,
            "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => Self::C,
            "java" | "kt" | "kts" | "jar" => Self::Java,
            "rb" | "erb" => Self::Ruby,
            "php" => Self::Php,
            "swift" => Self::Swift,
            "html" | "htm" | "xhtml" | "xml" | "vue" | "svelte" => Self::Html,
            "css" | "scss" | "sass" | "less" => Self::Css,
            "json" | "jsonc" | "json5" | "jsonl" => Self::Json,
            "toml" | "yaml" | "yml" | "ini" | "cfg" | "conf" | "properties" => Self::Config,
            "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" | "cmd" => Self::Shell,
            "sql" | "db" | "sqlite" | "sqlite3" => Self::Sql,
            "md" | "markdown" | "mdx" => Self::Markdown,
            "txt" | "log" | "rst" | "doc" | "docx" | "odt" | "rtf" => Self::Text,
            "pdf" => Self::Pdf,
            "csv" | "tsv" | "xls" | "xlsx" | "ods" => Self::Sheet,
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "avif" | "tif"
            | "tiff" => Self::Image,
            "mp3" | "wav" | "flac" | "ogg" | "m4a" | "mp4" | "mkv" | "mov" | "webm" | "avi" => {
                Self::Media
            }
            "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "7z" | "rar" => Self::Archive,
            "lock" => Self::Lock,
            "patch" | "diff" => Self::Git,
            _ => Self::File,
        }
    }

    /// The theme colour key this kind is tinted with.
    pub fn theme_key(self) -> &'static str {
        match self {
            Self::JavaScript | Self::Json | Self::Folder | Self::Go => "dir",
            Self::React | Self::C | Self::Docker | Self::File => "link",
            Self::Shell | Self::Sheet | Self::Sql => "exec",
            Self::Rust | Self::Html | Self::Java | Self::Archive | Self::Git => "archive",
            Self::Image => "image",
            Self::Python | Self::TypeScript | Self::Css | Self::Php | Self::Media => "media",
            Self::Markdown | Self::Text | Self::Config | Self::Lock => "doc",
            Self::Ruby | Self::Swift | Self::Pdf => "bad",
        }
    }

    /// SVG elements inside a 16x16 box, stroked by default.
    fn body(self) -> &'static str {
        match self {
            // Cog
            Self::Rust => {
                r#"<circle cx="8" cy="8" r="4.3"/><circle cx="8" cy="8" r="1.5"/>
<path stroke-width="1.7" d="M8 1.5V3.3M8 12.7V14.5M1.5 8H3.3M12.7 8H14.5M3.4 3.4L4.7 4.7M11.3 11.3L12.6 12.6M3.4 12.6L4.7 11.3M11.3 4.7L12.6 3.4"/>"#
            }
            // Two interlocking pieces
            Self::Python => {
                r#"<g fill="COLOR" stroke="none" fill-rule="evenodd">
<path d="M8 1C6 1 5 1.8 5 3V4.7H8.2V5.4H3.3C1.9 5.4 1 6.5 1 8.1S1.9 10.8 3.3 10.8H4.6V9.2C4.6 8 5.6 7.2 6.700 7.2H9.600C10.500 7.2 11.100 6.500 11.100 5.700V3C11.100 1.800 10 1 8 1ZM6.700 2.200A0.800 0.800 0 1 0 6.700 3.800A0.800 0.800 0 1 0 6.700 2.200Z"/>
<path transform="rotate(180 8 8)" d="M8 1C6 1 5 1.8 5 3V4.7H8.2V5.4H3.3C1.9 5.4 1 6.5 1 8.1S1.9 10.8 3.3 10.8H4.6V9.2C4.6 8 5.6 7.2 6.700 7.2H9.600C10.500 7.2 11.100 6.500 11.100 5.700V3C11.100 1.800 10 1 8 1ZM6.700 2.200A0.800 0.800 0 1 0 6.700 3.800A0.800 0.800 0 1 0 6.700 2.200Z"/></g>"#
            }
            Self::JavaScript => {
                r#"<rect x="1" y="1" width="14" height="14" rx="3" fill="COLOR" fill-opacity="0.22" stroke="none"/>
<path d="M6.3 6.5V11.2C6.3 13.2 4 13.3 3.2 12.2M12.8 7.2C11.8 6 9.3 6.3 9.3 8C9.3 9.7 12.9 9.3 12.9 11.200C12.900 13.100 10 13.400 8.900 12.100"/>"#
            }
            Self::TypeScript => {
                r#"<rect x="1" y="1" width="14" height="14" rx="3" fill="COLOR" fill-opacity="0.22" stroke="none"/>
<path d="M2.8 6.6H7.4M5.1 6.600V12.800M12.8 7.2C11.8 6 9.3 6.3 9.3 8C9.3 9.7 12.9 9.3 12.9 11.200C12.900 13.100 10 13.400 8.900 12.100"/>"#
            }
            // Atom
            Self::React => {
                r#"<g stroke-width="1"><ellipse cx="8" cy="8" rx="7" ry="2.7"/>
<ellipse cx="8" cy="8" rx="7" ry="2.7" transform="rotate(60 8 8)"/>
<ellipse cx="8" cy="8" rx="7" ry="2.7" transform="rotate(120 8 8)"/></g>
<circle cx="8" cy="8" r="1.4" fill="COLOR" stroke="none"/>"#
            }
            Self::Go => {
                r#"<path d="M7.400 5.800C4.800 3.800 1.500 5.200 1.500 8S4.800 12.200 7.200 10.500V8.400H5"/>
<ellipse cx="11.900" cy="8" rx="2.700" ry="3.200"/>"#
            }
            Self::C => {
                r#"<path d="M8 1.2L13.900 4.600V11.400L8 14.800L2.100 11.400V4.600Z"/>
<path d="M10.400 6.200C8.900 4.500 5.500 5.100 5.500 8S8.900 11.500 10.400 9.800"/>"#
            }
            // Cup with steam
            Self::Java => {
                r#"<path d="M2.500 7.500H11.500V10.500C11.500 12.500 10 14 8 14H6C4 14 2.500 12.500 2.500 10.500ZM11.500 8.500H12.300C14.500 8.500 14.300 11.800 11.300 11.800M5.500 1.800C4.500 3 6.500 3.800 5.500 5.200M8.700 1.800C7.700 3 9.700 3.800 8.700 5.200"/>"#
            }
            // Gem
            Self::Ruby => {
                r#"<path d="M4.500 2.500H11.500L14.500 6L8 14L1.500 6ZM1.500 6H14.500M5.500 6L8 14L10.500 6L8 2.500Z"/>"#
            }
            Self::Php => {
                r#"<path d="M4.500 4.500L1.500 8L4.500 11.500M11.500 4.500L14.500 8L11.500 11.500M6.300 6C6.500 3.800 10 4 9.800 6.200C9.700 7.600 8 7.700 8 9.300"/>
<circle cx="8" cy="11.900" r="0.900" fill="COLOR" stroke="none"/>"#
            }
            // Paper dart
            Self::Swift => {
                r#"<path d="M14.500 1.800L1.500 7L6.500 9.300L9 14.300ZM6.500 9.300L14.500 1.800"/>"#
            }
            Self::Html => {
                r#"<path d="M4.500 4.500L1.500 8L4.500 11.500M11.500 4.500L14.500 8L11.500 11.500M9.300 3L6.700 13"/>"#
            }
            Self::Css => {
                r#"<path stroke-width="1.5" d="M6.500 2L5 14M11.500 2L10 14M2.500 5.500H14M2 10.500H13.500"/>"#
            }
            Self::Json => {
                r#"<path d="M5.500 2C3.800 2 3.800 3 3.800 4.500C3.800 6.500 3.500 8 1.800 8C3.500 8 3.800 9.500 3.800 11.500C3.800 13 3.800 14 5.500 14M10.500 2C12.200 2 12.200 3 12.200 4.500C12.200 6.500 12.500 8 14.200 8C12.500 8 12.200 9.500 12.200 11.500C12.200 13 12.200 14 10.500 14"/>
<g fill="COLOR" stroke="none"><circle cx="6.300" cy="8" r="0.900"/><circle cx="9.700" cy="8" r="0.900"/></g>"#
            }
            // Sliders
            Self::Config => {
                r#"<path d="M2 3.500H8M12 3.500H14M2 8H3M7 8H14M2 12.500H9M13 12.500H14"/>
<circle cx="10" cy="3.500" r="1.800"/><circle cx="5" cy="8" r="1.800"/><circle cx="11" cy="12.500" r="1.800"/>"#
            }
            Self::Shell => {
                r#"<rect x="1.200" y="2.200" width="13.600" height="11.600" rx="2.500"/>
<path d="M4 5.500L6.500 8L4 10.500M8.500 10.800H12"/>"#
            }
            // Cylinder
            Self::Sql => {
                r#"<ellipse cx="8" cy="3.500" rx="5.500" ry="2.200"/>
<path d="M2.500 3.500V12.500C2.500 13.700 5 14.700 8 14.700S13.500 13.700 13.500 12.500V3.500M2.500 8C2.500 9.200 5 10.200 8 10.200S13.500 9.200 13.500 8"/>"#
            }
            Self::Markdown => {
                r#"<rect x="0.800" y="3" width="14.400" height="10" rx="2"/>
<path d="M3.300 10.500V5.800L5.400 8.200L7.500 5.800V10.500M11.400 5.500V10.200M9.500 8.500L11.400 10.500L13.300 8.500"/>"#
            }
            Self::Text => {
                r#"<path d="M3 2.500C3 1.900 3.400 1.500 4 1.500H9.500L13 5V13.500C13 14.100 12.600 14.500 12 14.500H4C3.400 14.500 3 14.100 3 13.500ZM5.500 6.500H8M5.500 9H10.500M5.500 11.500H10.500"/>"#
            }
            Self::Pdf => {
                r#"<path d="M3 7V2.500C3 1.900 3.400 1.500 4 1.500H9.500L13 5V7M3 13V13.500C3 14.100 3.400 14.500 4 14.500H12C12.600 14.500 13 14.100 13 13.500V13M9.300 1.800V5.200H12.700"/>
<rect x="1.500" y="7.500" width="13" height="5" rx="1.200" fill="COLOR" stroke="none"/>"#
            }
            Self::Sheet => {
                r#"<rect x="1.800" y="2.200" width="12.400" height="11.600" rx="1.800"/>
<path d="M2 6H14M2 10H14M6.500 6V13.500"/>"#
            }
            Self::Image => {
                r#"<rect x="1.500" y="2.500" width="13" height="11" rx="2"/>
<circle cx="10.800" cy="5.800" r="1.300" fill="COLOR" stroke="none"/>
<path d="M2 12L6 7.500L9.500 11.500L11.200 9.800L14 12.500"/>"#
            }
            Self::Media => {
                r#"<circle cx="8" cy="8" r="6.500"/>
<path fill="COLOR" stroke-width="1" d="M6.400 5.200L11 8L6.400 10.800Z"/>"#
            }
            // Box with a zip
            Self::Archive => {
                r#"<rect x="2.500" y="1.500" width="11" height="13" rx="2"/>
<g fill="COLOR" stroke="none"><path d="M6.300 2H8V3.700H6.300ZM8 3.700H9.700V5.400H8ZM6.300 5.400H8V7.100H6.300ZM8 7.100H9.700V8.800H8Z"/></g>
<rect x="6.400" y="9.500" width="3.200" height="3" rx="0.800" stroke-width="1.100"/>"#
            }
            Self::Lock => {
                r#"<rect x="2.800" y="7" width="10.400" height="7.500" rx="1.800"/>
<path d="M5 7V5C5 0.800 11 0.800 11 5V7M8 10V11.500"/>"#
            }
            // Branch
            Self::Git => {
                r#"<circle cx="4.500" cy="3.500" r="1.800"/><circle cx="4.500" cy="12.500" r="1.800"/><circle cx="11.500" cy="5" r="1.800"/>
<path d="M4.500 5.500V10.500M11.500 7C11.500 10 7 8.500 4.800 10.500"/>"#
            }
            // Stacked containers
            Self::Docker => {
                r#"<g stroke-width="1.200"><rect x="5.500" y="2" width="5" height="4.500" rx="0.800"/>
<rect x="2" y="8.500" width="5" height="5" rx="0.800"/><rect x="9" y="8.500" width="5" height="5" rx="0.800"/></g>"#
            }
            Self::Folder => icons::FOLDER,
            Self::File => {
                r#"<path d="M3 2.500C3 1.900 3.400 1.500 4 1.500H9.500L13 5V13.500C13 14.100 12.600 14.500 12 14.500H4C3.400 14.500 3 14.100 3 13.500ZM9.300 1.800V5.200H12.700"/>"#
            }
        }
    }
}

/// Draws the icon in a size x size box at (x, y) in `color`.
pub fn draw(kind: FileKind, x: i32, y: i32, size: i32, color: Color) {
    icons::draw(kind.body(), x, y, size, color);
}

#[cfg(test)]
mod tests {
    use super::*;
    use fltk::image::SvgImage;

    const ALL: [FileKind; 29] = {
        use FileKind::*;
        [
            Rust, Python, JavaScript, TypeScript, React, Go, C, Java, Ruby, Php, Swift, Html, Css,
            Json, Config, Shell, Sql, Markdown, Text, Pdf, Sheet, Image, Media, Archive, Lock, Git,
            Docker, Folder, File,
        ]
    };

    #[test]
    fn classifies_paths() {
        let cases = [
            ("src/main.rs", FileKind::Rust),
            ("a\\b\\App.TSX", FileKind::React),
            ("index.ts", FileKind::TypeScript),
            ("Dockerfile", FileKind::Docker),
            ("deploy/Makefile", FileKind::Config),
            (".gitignore", FileKind::Git),
            ("Cargo.lock", FileKind::Lock),
            ("package-lock.json", FileKind::Lock),
            ("Cargo.toml", FileKind::Config),
            (".env.local", FileKind::Config),
            ("docs/", FileKind::Folder),
            ("docs\\", FileKind::Folder),
            ("dir.rs/notes", FileKind::File),
            ("mystery.qqq", FileKind::File),
        ];
        for (path, kind) in cases {
            assert_eq!(FileKind::of(path), kind, "{path}");
        }
    }

    #[test]
    fn every_icon_loads() {
        for kind in ALL {
            let svg = icons::svg(kind.body(), (200, 120, 40));
            assert!(!svg.contains("COLOR"), "{kind:?}");
            assert!(SvgImage::from_data(&svg).is_ok(), "{kind:?}");
        }
    }
}
