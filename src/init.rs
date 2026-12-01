use std::{
    fs::File,
    io::{self, Write},
    path::Path,
};

use crate::{
    commands::{self, Failure},
    config::{CONFIG_FILE, MAX_SLUG, valid_slug},
    glob,
    release::{is_calculator_file, read_limited},
    variable::{self, MAX_FILE_SIZE, TYPE_PROGRAM, TYPE_PROTECTED_PROGRAM},
};

const BUILD_FOLDER: &str = "bin";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Program,
    Runnable,
    Data,
}

#[derive(Debug)]
struct Found {
    path: String,
    name: String,
    kind: Kind,
}

#[derive(Debug)]
struct Scan {
    found: Vec<Found>,
    skipped: Vec<String>,
    in_build_folder: bool,
}

fn slug_from(name: &str) -> String {
    let mapped: String = name
        .to_lowercase()
        .chars()
        .map(|char| {
            if char.is_ascii_lowercase() || char.is_ascii_digit() {
                char
            } else {
                '-'
            }
        })
        .collect();
    let cut: String = mapped.trim_matches('-').chars().take(MAX_SLUG).collect();
    cut.trim_end_matches('-').to_string()
}

fn calculator_files(folder: &Path, pattern: &str) -> io::Result<Vec<String>> {
    Ok(glob::expand(folder, pattern)?
        .into_iter()
        .filter(|path| is_calculator_file(path))
        .collect())
}

fn scan(folder: &Path) -> io::Result<Scan> {
    let mut paths = calculator_files(folder, &format!("{BUILD_FOLDER}/*"))?;
    let in_build_folder = !paths.is_empty();
    if !in_build_folder {
        paths = calculator_files(folder, "*")?;
    }
    let mut scan = Scan {
        found: Vec::new(),
        skipped: Vec::new(),
        in_build_folder,
    };
    for path in paths {
        let content = match read_limited(&folder.join(&path), MAX_FILE_SIZE) {
            Ok(content) => content,
            Err(error) => {
                scan.skipped.push(format!("{path}: {error}"));
                continue;
            }
        };
        match variable::parse(&content) {
            Ok(parsed) => scan.found.push(Found {
                kind: match parsed.kind {
                    TYPE_PROGRAM | TYPE_PROTECTED_PROGRAM => Kind::Program,
                    _ if parsed.library_version().is_some() || parsed.is_python() => Kind::Runnable,
                    _ => Kind::Data,
                },
                name: parsed.display_name(),
                path,
            }),
            Err(error) => scan.skipped.push(format!("{path}: {error}")),
        }
    }
    scan.found.sort_by_key(|file| file.kind);
    Ok(scan)
}

fn pick_main(found: &[Found]) -> Option<&str> {
    let names = |kind: Kind| -> Vec<&str> {
        found
            .iter()
            .filter(|file| file.kind == kind)
            .map(|file| file.name.as_str())
            .collect()
    };
    match (
        names(Kind::Program).as_slice(),
        names(Kind::Runnable).as_slice(),
    ) {
        ([program], _) => Some(*program),
        ([], [runnable]) => Some(*runnable),
        _ => None,
    }
}

fn quote(text: &str) -> String {
    let mut quoted = String::from("\"");
    for char in text.chars() {
        match char {
            '"' | '\\' => {
                quoted.push('\\');
                quoted.push(char);
            }
            _ if char.is_control() => quoted.push_str(&format!("\\u{:04X}", u32::from(char))),
            _ => quoted.push(char),
        }
    }
    quoted.push('"');
    quoted
}

fn render(project: &str, scan: &Scan, main: Option<&str>) -> String {
    let use_globs = scan.in_build_folder && scan.skipped.is_empty();
    let mut entries: Vec<String> = Vec::new();
    for file in &scan.found {
        let entry = match file.path.rsplit_once('.') {
            Some((_, extension)) if use_globs => quote(&format!("{BUILD_FOLDER}/*.{extension}")),
            _ => quote(&file.path),
        };
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    let mut text = format!(
        "project = {}\nfiles   = [{}]\n",
        quote(project),
        entries.join(", ")
    );
    if let Some(main) = main {
        text.push_str(&format!("main    = {}\n", quote(main)));
    }
    text
}

fn already_exists() -> Failure {
    Failure::Error(format!(
        "{CONFIG_FILE} already exists in this folder, edit it or delete it to start over"
    ))
}

pub fn init(folder: &Path, project: Option<String>) -> Result<(), Failure> {
    if folder.join(CONFIG_FILE).exists() {
        return Err(already_exists());
    }
    let project = match project {
        Some(project) => project,
        None => folder
            .canonicalize()
            .ok()
            .and_then(|path| {
                path.file_name()
                    .map(|name| slug_from(&name.to_string_lossy()))
            })
            .unwrap_or_default(),
    };
    if !valid_slug(&project) {
        return Err(Failure::Error(format!(
            "{project:?} is not a CEagle project slug, slugs are 2 to 32 lowercase letters, digits and - and start with a letter or digit, run ceagle init --project SLUG"
        )));
    }
    let scan = scan(folder)
        .map_err(|error| Failure::Error(format!("failed to list the calculator files: {error}")))?;
    for skipped in &scan.skipped {
        println!("Skipped {skipped}");
    }
    if scan.found.is_empty() {
        return Err(Failure::Error(format!(
            "there are no readable calculator files in {BUILD_FOLDER}/ or in this folder, build your project first and run ceagle init again"
        )));
    }
    let main = pick_main(&scan.found);
    let text = render(&project, &scan, main);
    File::create_new(folder.join(CONFIG_FILE))
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|error| match error.kind() {
            io::ErrorKind::AlreadyExists => already_exists(),
            _ => Failure::Error(format!("failed to write {CONFIG_FILE}: {error}")),
        })?;
    println!("Wrote {CONFIG_FILE}:\n\n{text}");
    if main.is_none() {
        println!(
            "No main file was picked. If people run one of these variables, add main = \"NAME\" to {CONFIG_FILE}.\n"
        );
    }
    commands::check_local(folder)?;
    println!(
        "\nNext, create the project {project} on ceagle.cc if it does not exist yet, then run ceagle publish --version 1.0.0."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use super::*;
    use crate::{
        config::Config,
        variable::{TYPE_APPVAR, build, sized},
    };

    fn folder(name: &str, files: &[(&str, Vec<u8>)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("ceagle-init-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        for (path, content) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        root
    }

    fn program(name: &[u8]) -> Vec<u8> {
        build(TYPE_PROGRAM, name, &sized(&[0xDE, 0x2A, 0x48, 0x2A]))
    }

    fn appvar(name: &[u8], body: &[u8]) -> Vec<u8> {
        build(TYPE_APPVAR, name, &sized(body))
    }

    fn main_of(name: &str, files: &[(&str, Vec<u8>)]) -> Option<String> {
        let root = folder(name, files);
        let scan = scan(&root).unwrap();
        fs::remove_dir_all(root).unwrap();
        pick_main(&scan.found).map(String::from)
    }

    #[test]
    fn derives_slugs_from_folder_names() {
        assert_eq!(slug_from("Maze Run"), "maze-run");
        assert_eq!(slug_from("MAZERUN"), "mazerun");
        assert_eq!(slug_from("Été Labyrinthe!"), "t--labyrinthe");
        assert_eq!(slug_from(&"a".repeat(40)), "a".repeat(32));
        assert_eq!(slug_from(&format!("{}-b", "a".repeat(31))), "a".repeat(31));
        assert_eq!(slug_from(""), "");
        assert_eq!(slug_from("___"), "");
        assert!(!valid_slug(&slug_from("x")));
    }

    #[test]
    fn picks_the_main_variable() {
        assert_eq!(
            main_of(
                "one",
                &[
                    ("bin/MAZERUN.8xp", program(b"MAZERUN")),
                    ("bin/MAZEPK.8xv", appvar(b"MAZEPK", &[1])),
                ]
            )
            .as_deref(),
            Some("MAZERUN")
        );
        assert_eq!(
            main_of(
                "two",
                &[("bin/A.8xp", program(b"A")), ("bin/B.8xp", program(b"B"))]
            ),
            None
        );
        assert_eq!(
            main_of(
                "library",
                &[
                    ("FONTLIB.8xv", appvar(b"FONTLIB", &[0xC0, 0xC1, 2])),
                    ("DATA.8xv", appvar(b"DATA", &[1, 2])),
                ]
            )
            .as_deref(),
            Some("FONTLIB")
        );
        assert_eq!(
            main_of(
                "python",
                &[("bin/SNAKE.8xv", appvar(b"SNAKE", b"PYCDprint(1)"))]
            )
            .as_deref(),
            Some("SNAKE")
        );
        assert_eq!(
            main_of("data", &[("bin/DATA.8xv", appvar(b"DATA", &[1]))]),
            None
        );
    }

    #[test]
    fn refuses_an_existing_config() {
        let root = folder(
            "existing",
            &[
                ("ceagle.toml", b"project = \"mine\"".to_vec()),
                ("bin/MAZERUN.8xp", program(b"MAZERUN")),
            ],
        );
        let Err(Failure::Error(error)) = init(&root, Some("mazerun".into())) else {
            panic!("init overwrote {CONFIG_FILE}");
        };
        assert!(error.contains("already exists"));
        assert_eq!(
            fs::read_to_string(root.join(CONFIG_FILE)).unwrap(),
            "project = \"mine\""
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn writes_globs_for_the_build_folder() {
        let root = folder(
            "globs",
            &[
                ("bin/MAZEPK1.8xv", appvar(b"MAZEPK1", &[1])),
                ("bin/MAZERUN.8xp", program(b"MAZERUN")),
                ("bin/MAZESAVE.8xv", appvar(b"MAZESAVE", &[2])),
                ("bin/MAZERUN.bin", vec![0; 4]),
            ],
        );
        assert_eq!(init(&root, None), Ok(()));
        let config = Config::load(&root).unwrap();
        assert_eq!(
            config.project,
            format!("ceagle-init-globs-{}", std::process::id())
        );
        assert_eq!(config.files, ["bin/*.8xp", "bin/*.8xv"]);
        assert_eq!(config.main.as_deref(), Some("MAZERUN"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lists_files_and_skips_broken_ones() {
        let mut broken = program(b"BROKEN");
        let last = broken.len() - 1;
        broken[last] ^= 0xFF;
        let root = folder(
            "list",
            &[
                ("A B.8xv", appvar(b"AB", &[1])),
                ("BROKEN.8xp", broken),
                ("GAME.8xp", program(b"GAME")),
            ],
        );
        let scan = scan(&root).unwrap();
        assert_eq!(scan.skipped.len(), 1);
        assert!(scan.skipped[0].starts_with("BROKEN.8xp: the checksum"));
        let text = render("game", &scan, pick_main(&scan.found));
        let config = Config::parse(&text).unwrap();
        assert_eq!(config.files, ["GAME.8xp", "A B.8xv"]);
        assert_eq!(config.main.as_deref(), Some("GAME"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn quotes_any_path_as_a_toml_string() {
        let path = "bin/a\"b\\c\td\u{1}é.8xv";
        let text = format!("project = \"game\"\nfiles = [{}]", quote(path));
        assert_eq!(Config::parse(&text).unwrap().files, [path]);
    }
}
