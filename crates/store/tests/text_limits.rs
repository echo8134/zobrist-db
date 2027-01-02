//! Text with letters of one to four bytes at every place where a collection stores, cuts, orders
//! or finds it. A limit in bytes can fall on any byte inside a letter.

#![expect(
    clippy::unwrap_used,
    reason = "a helper that cannot read its own fixture fails the test"
)]

use std::collections::BTreeSet;
use std::error::Error;
use std::io::{Cursor, Write};
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::{env, fs, process, slice};

use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};
use zobrist_core::game::{Game, GameBuilder, Outcome, Tag};
use zobrist_core::rules::ChessPosition;
use zobrist_store::{
    AnnotationQuery, Condition, Database, DatabaseWriter, GameColumn, GameKey, GameQuery, Name,
    NameColumn, NameKind, NameQuery, PendingWrite, PgnBatch, PgnGameRow, PlayerSearch,
    PositionQuery, RatedPlayers, SearchText, append_database_game, back_up_database, copy_games,
    export_pgn, import_pgn_for_task, list_pgn_games, pgn_eco, pgn_rating, replace_database_game,
    zip_pgns,
};

#[path = "shared/indexes.rs"]
mod indexes;
#[path = "../../core/tests/shared/letters.rs"]
mod letters;
#[path = "shared/lists.rs"]
mod lists;
#[path = "shared/positions.rs"]
mod positions;
#[path = "../../core/tests/shared/random.rs"]
mod random;
#[path = "shared/rows.rs"]
mod rows;

use indexes::{indexes, without_index};
use letters::{Cuts, LETTERS, ending_with, with_another_letter};
use random::Random;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// The most bytes of a tag in a list.
const FIELD: usize = 1024;
/// Letters that differ only in their last byte.
const TWINS: [[char; 2]; 4] = [['x', 'y'], ['é', 'è'], ['あ', 'い'], ['𝄞', '𝄟']];

struct Directory(PathBuf);

impl Directory {
    fn new(test: &str) -> Self {
        let path = env::temp_dir().join(format!("zobrist-text-{test}-{}", process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn game(tags: &[(&str, &str)], comment: Option<&str>) -> Game {
    let tags = tags.iter().map(|(name, value)| Tag {
        name: (*name).to_owned(),
        value: (*value).to_owned(),
    });
    let mut game = GameBuilder::new(tags.collect(), ChessPosition::default());
    game.play("e4".parse().unwrap()).unwrap();
    if let Some(comment) = comment {
        game.comment(comment.to_owned());
    }
    game.finish(Outcome::Draw)
}

/// Stores all games but the last three at once, so that no index lists these.
fn store(path: &Path, games: &[Game]) -> Result<()> {
    let (first, last) = games.split_at(games.len() - 3);
    let mut writer = DatabaseWriter::create(path)?;
    for game in first {
        writer.push(game)?;
    }
    writer.finish()?;
    for game in last {
        append_database_game(path, game)?;
    }
    Ok(())
}

/// Checks that the collection holds exactly these games, read together and one by one.
fn assert_holds(path: &Path, games: &[Game]) -> Result<()> {
    let mut database = Database::open(path)?;
    database.verify()?;
    let stored: std::result::Result<Vec<_>, _> = database.games()?.collect();
    assert!(stored? == games, "the games of {}", path.display());
    for (number, game) in (1..).zip(games) {
        let number = NonZeroU64::new(number).ok_or("zero")?;
        assert!(
            database.game(number)?.as_ref() == Some(game),
            "game {number}"
        );
    }
    Ok(())
}

/// Checks the lists, the names and a position with and without an index.
fn assert_lists(path: &Path, games: &[Game], conditions: &[Condition]) -> Result<()> {
    const COLUMNS: [GameColumn; 7] = [
        GameColumn::Number,
        GameColumn::Players,
        GameColumn::White,
        GameColumn::Black,
        GameColumn::Result,
        GameColumn::Date,
        GameColumn::Event,
    ];
    store(path, games)?;
    assert_holds(path, games)?;
    let rows = rows::of(games);
    let orders = COLUMNS.map(|column| [(column, false), (column, true)]);
    let mut queries: Vec<_> = orders
        .as_flattened()
        .iter()
        .map(|o| (*o, &[][..]))
        .collect();
    let orders = orders.as_flattened().iter().cycle();
    queries.extend(orders.copied().zip(conditions.chunks(1)));
    let mut databases = [Database::open(path)?, without_index(path)?];
    databases[0].verify_index()?;
    for ((sort, descending), conditions) in queries {
        let query = GameQuery {
            conditions: conditions.to_vec(),
            sort,
            descending,
        };
        let expected = lists::list(&rows, &query);
        for (index, database) in databases.iter_mut().enumerate() {
            // Without an index a page is a part of the same sort.
            let pages = [NonZeroUsize::new(2), None];
            for page in pages.into_iter().skip(index) {
                let found = database.query(&query, page)?;
                let case = format!("database {index}, {query:?} {page:?}");
                assert_eq!(found.total, expected.len(), "{case}");
                assert!(found.rows == lists::on_page(&expected, page), "{case}");
            }
        }
    }
    assert_names(&databases, &rows)?;
    assert_position(&mut databases, games)
}

fn assert_names(databases: &[Database], rows: &[PgnGameRow]) -> Result<()> {
    for kind in [NameKind::Player, NameKind::Event] {
        for (sort, descending) in [
            (NameColumn::Name, false),
            (NameColumn::Name, true),
            (NameColumn::Games, true),
            (NameColumn::Elo, false),
            (NameColumn::Years, true),
        ] {
            let query = NameQuery {
                kind,
                find: String::new(),
                sort,
                descending,
            };
            let expected = lists::names(rows, &query);
            for database in databases {
                for page in [NonZeroUsize::MIN, NonZeroUsize::MIN.saturating_add(1)] {
                    let found = database.names(&query, page, &[])?;
                    assert_eq!(found.total, expected.len(), "{query:?}");
                    let expected = lists::on_page(&expected, Some(page));
                    assert!(found.rows == expected, "{query:?} {page}");
                }
            }
        }
    }
    Ok(())
}

/// A page is remembered if its texts are short enough, so each is asked for twice.
fn assert_position(databases: &mut [Database], games: &[Game]) -> Result<()> {
    let target = ChessPosition::default();
    let query = PositionQuery {
        target: target.clone(),
        ..PositionQuery::default()
    };
    let expected = positions::Collections::new(&[games.to_vec()]).answer(&query, |_| true);
    let rows: Vec<_> = expected.rows.into_iter().map(|game| game.row).collect();
    for database in databases {
        for page in [1, 2, 1, 2].map(NonZeroUsize::new) {
            let found = database.search_position(&target, None, page.ok_or("zero")?)?;
            assert_eq!(found.games.total, rows.len());
            assert!(found.games.rows == lists::on_page(&rows, page), "{page:?}");
        }
    }
    Ok(())
}

/// Texts of about a kibibyte. Some differ only behind it, and some break a line there.
fn long_texts() -> Vec<String> {
    let mut cuts = Cuts::default();
    let mut texts = Vec::new();
    for letter in LETTERS {
        for length in FIELD - 1..=FIELD + letter.len_utf8() {
            let text = ending_with(letter, length);
            if length > FIELD {
                cuts.note(&text, FIELD);
                texts.push(format!("{text} behind"));
            }
            texts.push(text);
        }
    }
    cuts.assert_complete();
    for length in FIELD - 2..=FIELD {
        for line in ["\r\n", "\n", "\r", "\t", "\n\r\n"] {
            texts.push(format!("{}{line}yé", "x".repeat(length)));
        }
    }
    texts
}

#[test]
fn a_list_cuts_every_field_between_two_letters() {
    let texts = long_texts();
    // White space of one, two and three bytes, so that the limit cuts some of these numbers.
    let spaces = [" ", "\u{a0}", "\u{2003}"];
    let ratings: Vec<_> = (FIELD - 6..=FIELD + 1)
        .flat_map(|length| {
            spaces.map(|space| {
                let spaces = space.repeat(length / space.len());
                format!("{}{spaces}2456", " ".repeat(length % space.len()))
            })
        })
        .collect();
    let mut random = Random(1024);
    let mut any =
        |texts: &[String]| texts[random.below(u16::try_from(texts.len()).unwrap())].clone();
    let games: Vec<_> = (0..2 * texts.len())
        .map(|index| {
            let text = |column: usize| texts[(index + 17 * column) % texts.len()].as_str();
            let date = ["", "1998.05.17", "2003-"][index % 3].to_owned() + text(3);
            let utc_date = ["2011.", "", "1987"][index / 3 % 3].to_owned() + text(4);
            let eco = ["", "B12", " e99/"][index % 3].to_owned() + text(5);
            let [white_elo, black_elo] = [any(&ratings), any(&ratings)];
            let tags = [
                ("White", text(0)),
                ("Black", text(1)),
                ("Event", text(2)),
                ("Date", &date),
                ("UTCDate", &utc_date),
                ("ECO", &eco),
                (
                    "WhiteElo",
                    if index % 5 == 0 { text(6) } else { &white_elo },
                ),
                ("BlackElo", &black_elo),
            ];
            // Some games lack the last ones.
            game(&tags[..8 - index % 4], None)
        })
        .collect();

    let mut conditions = vec![
        Condition::Years(1998..=2003),
        Condition::Years(2011..=2011),
        Condition::Codes(0..=112),
        Condition::Codes(499..=499),
        Condition::Ratings(RatedPlayers::One, 1..=245),
        Condition::Ratings(RatedPlayers::Both, 24..=2456),
        Condition::Ratings(RatedPlayers::Average, 200..=2000),
        // No row shows a text that is longer than its field.
        Condition::White(Name::Whole(texts[1].clone())),
    ];
    let rows = rows::of(&games);
    for (index, row) in rows.iter().take(texts.len()).step_by(5).enumerate() {
        let whole = Name::Whole;
        conditions.push(match index % 4 {
            0 => Condition::White(whole(row.white.clone())),
            1 => Condition::Black(whole(row.black.clone())),
            2 => Condition::Event(whole(row.event.clone())),
            _ => Condition::Pair(whole(row.black.clone()), whole(row.white.clone())),
        });
    }
    let directory = Directory::new("fields");
    assert_lists(&directory.0.join("games"), &games, &conditions).unwrap();
}

#[test]
fn a_list_of_a_file_cuts_every_field_like_that_of_a_collection() {
    // A tag of a file cannot break a line.
    let texts = long_texts();
    let texts: Vec<_> = texts
        .iter()
        .filter(|text| !text.contains(['\r', '\n']))
        .collect();
    assert!(texts.iter().any(|text| text.contains('\t')));
    let games: Vec<_> = (0..texts.len())
        .map(|index| {
            let text = |column: usize| texts[(index + 17 * column) % texts.len()].as_str();
            let date = "1998.05.17".to_owned() + text(3);
            let columns = ["White", "Black", "Event", "ECO", "WhiteElo", "BlackElo"];
            let mut tags: Vec<_> = (0..)
                .zip(columns)
                .map(|(c, name)| (name, text(c)))
                .collect();
            tags.push(("Date", &date));
            tags.push(("Result", "1/2-1/2"));
            game(&tags, None)
        })
        .collect();
    let directory = Directory::new("file");
    let [path, pgn] = ["games", "games.pgn"].map(|name| directory.0.join(name));
    store(&path, &games).unwrap();
    let mut database = Database::open(&path).unwrap();
    let report = export_pgn(&mut database, &pgn, &PendingWrite::default()).unwrap();
    assert_eq!((report.games, report.problems), (games.len() as u64, 0));
    let (rows, problems, _) = list_pgn_games(&pgn).unwrap();
    assert_eq!(rows.len(), games.len());
    for (row, expected) in rows.iter().zip(rows::of(&games)) {
        assert_eq!(*row, expected);
    }
    assert_eq!(problems, 0);
}

#[test]
fn short_names_that_share_bytes_are_kept_apart() {
    // An index stores only the bytes of a name that differ from those of the one before it.
    let letters = [
        "a",
        "e",
        "é",
        "è",
        "あ",
        "い",
        "ア",
        "𝄞",
        "𝄟",
        "🙂",
        "\u{10ffff}",
    ];
    let mut random = Random(4);
    let mut names = BTreeSet::new();
    let mut name = || {
        let length = random.below(4);
        let name: String = (0..length).map(|_| letters[random.below(11)]).collect();
        names.insert(name.clone());
        name
    };
    let games: Vec<_> = (0..500)
        .map(|_| {
            let [white, black, event, date] = [name(), name(), name(), name()];
            let tags = [
                ("White", white.as_str()),
                ("Black", &black),
                ("Event", &event),
                ("Date", &date),
            ];
            game(&tags, None)
        })
        .collect();
    assert!(names.contains("") && names.len() > 300, "{}", names.len());

    let mut conditions = Vec::new();
    for (index, name) in names.into_iter().step_by(3).enumerate() {
        conditions.push(match index % 5 {
            0 => Condition::White(Name::Whole(name)),
            1 => Condition::Player(Name::Whole(name)),
            2 => Condition::Event(Name::Whole(name)),
            3 => Condition::Player(Name::Part(name)),
            _ => Condition::Event(Name::Part(name)),
        });
    }
    let directory = Directory::new("short");
    assert_lists(&directory.0.join("games"), &games, &conditions).unwrap();
}

#[test]
fn texts_of_every_length_come_back_unchanged() {
    // The number before a text needs another byte from 128 and from 16,384 bytes on. Files are
    // read in blocks of 16 KiB, and these blocks end inside the long texts.
    let lengths = (0..=5)
        .chain(126..=130)
        .chain(16_381..=16_387)
        .chain(70_000..=70_003);
    let texts = lengths.flat_map(|length| ['x', 'é', '棋', '🙂'].map(|l| ending_with(l, length)));
    let texts: Vec<_> = texts.collect();
    let mut games: Vec<_> = texts
        .iter()
        .zip(texts.iter().rev())
        .map(|(one, other)| {
            let name = if one.len() < 1000 { one } else { "Round" };
            let tags = [("White", one.as_str()), ("Site", other), (name, "Ada")];
            let mut game = GameBuilder::new(
                tags.map(|(name, value)| Tag {
                    name: name.to_owned(),
                    value: value.to_owned(),
                })
                .to_vec(),
                ChessPosition::default(),
            );
            game.comment(other.clone());
            game.play("e4".parse().unwrap()).unwrap();
            game.comment(one.clone());
            game.comment(other.clone());
            game.begin_variation().unwrap();
            game.comment(one.clone());
            game.play("d4".parse().unwrap()).unwrap();
            game.comment(other.clone());
            game.end_variation();
            game.comment(one.clone());
            game.play("e5".parse().unwrap()).unwrap();
            game.finish(Outcome::Unknown)
        })
        .collect();
    // With so many games there is an index, which finds the texts of a single game.
    games.extend((0..80).map(|number| game(&[("White", &number.to_string())], None)));
    let directory = Directory::new("lengths");
    let path = directory.0.join("games");
    store(&path, &games).unwrap();
    assert_ne!(indexes(&fs::read(&path).unwrap()), []);
    assert_holds(&path, &games).unwrap();
    for place in (0..games.len()).step_by(9) {
        let new = games[(place + 31) % games.len()].clone();
        let id = Database::open(&path).unwrap().id();
        let number = NonZeroU64::MIN.saturating_add(place as u64);
        replace_database_game(&path, id, number, &new, &games[place]).unwrap();
        games[place] = new;
    }
    assert_holds(&path, &games).unwrap();
    let copy = directory.0.join("copy");
    back_up_database(&path, &copy, &PendingWrite::default()).unwrap();
    assert_holds(&copy, &games).unwrap();
}

#[test]
fn a_letter_is_found_by_what_a_player_types_for_it() {
    let forms = |letter: &str| {
        [
            letter.to_owned(),
            format!("x{letter}"),
            format!("{letter}x"),
            format!("x{letter}x"),
        ]
    };
    let mut games = Vec::new();
    let mut typed_for = Vec::new();
    for (letters, typed) in lists::PLAIN {
        for letter in letters.chars() {
            let letter = letter.to_string();
            let [name, other] = [format!("X{letter}x"), format!("7{letter}7")];
            games.push(game(
                &[("White", &name), ("Black", "?"), ("Event", &other)],
                None,
            ));
            typed_for.push(typed);
            for (typed, name) in forms(typed).iter().zip(forms(&letter)) {
                for typed in [typed, &name, &typed.to_uppercase()] {
                    let case = format!("{typed:?} {name:?}");
                    assert!(SearchText::new(typed).is_in(&name), "{case}");
                    assert!(PlayerSearch::new(typed).finds(&name), "{case}");
                }
                assert!(!SearchText::new("q").is_in(&name), "{name:?}");
                assert!(!PlayerSearch::new("q").finds(&name), "{name:?}");
            }
        }
    }
    assert!(games.len() > 150);

    let directory = Directory::new("typed");
    let path = directory.0.join("games");
    store(&path, &games).unwrap();
    for mut database in [
        Database::open(&path).unwrap(),
        without_index(&path).unwrap(),
    ] {
        for (_, typed) in lists::PLAIN {
            let expected = (1..).zip(&typed_for).filter(|(_, other)| **other == typed);
            let expected: Vec<u64> = expected.map(|(number, _)| number).collect();
            for condition in [
                Condition::Player(Name::Part(format!("x{typed}x"))),
                Condition::Event(Name::Part(format!("7{typed}7"))),
            ] {
                let query = GameQuery {
                    conditions: vec![condition],
                    ..GameQuery::default()
                };
                let found = database.query(&query, None).unwrap().rows;
                let found: Vec<_> = found.iter().map(|row| row.number).collect();
                assert_eq!(found, expected, "{query:?}");
            }
        }
    }
}

#[test]
fn a_rating_or_code_with_one_wrong_letter_is_unknown() {
    // Digits of other scripts have two, three and four bytes.
    let digits = ["٣", "３", "𝟗"];
    assert_eq!(pgn_rating("2400"), Some(2400));
    let others = digits.iter().flat_map(|digit| {
        (0..4).map(move |place| {
            (
                place,
                format!("{}{digit}{}", &"2400"[..place], &"2400"[place + 1..]),
            )
        })
    });
    let around = LETTERS
        .iter()
        .flat_map(|l| [(0, format!("{l}2400")), (4, format!("2400{l}"))]);
    for (_, wrong) in with_another_letter("2400").chain(others).chain(around) {
        assert_eq!(pgn_rating(&wrong), None, "{wrong}");
    }
    for empty in ["", "x", "é", "棋", "🙂", "\u{2003}"] {
        assert_eq!((pgn_rating(empty), pgn_eco(empty)), (None, None), "{empty}");
    }

    assert_eq!(pgn_eco("B90"), Some(190));
    for (index, wrong) in with_another_letter("B90/05") {
        // Only the first three letters count.
        assert_eq!(pgn_eco(&wrong), (index > 2).then_some(190), "{wrong}");
    }
    for digit in digits {
        for wrong in [
            format!("B{digit}0"),
            format!("B9{digit}"),
            format!("{digit}90"),
        ] {
            assert_eq!(pgn_eco(&wrong), None, "{wrong}");
        }
    }
    for space in [" ", "\u{a0}", "\u{2003}"] {
        assert_eq!(pgn_rating(&format!("{space}2400{space}")), Some(2400));
        assert_eq!(pgn_eco(&format!("{space}b90{space}")), Some(190));
    }
}

/// Pairs of texts that differ only in the last byte of their last letter. In some of them this
/// letter lies at or behind the limit of a field.
fn twins() -> Vec<[String; 2]> {
    let mut twins = Vec::new();
    for [one, other] in TWINS {
        let width = one.len_utf8();
        for length in [0, 1].into_iter().chain(FIELD - width..=FIELD + width) {
            let before = ending_with(one, length);
            twins.push([one, other].map(|letter| format!("{before}{letter}")));
        }
    }
    twins
}

#[test]
fn a_copied_game_is_known_only_if_every_letter_is_the_same() {
    let twins = twins();
    let games = |side: usize| -> Vec<Game> {
        let texts = twins.iter().map(|twins| twins[side].as_str());
        let games = texts.flat_map(|text| {
            [
                game(&[("White", text)], None),
                game(&[("Black", text)], None),
                game(&[("Event", text)], None),
                game(&[("Round", text)], None),
                game(&[("White", "Ada")], Some(text)),
            ]
        });
        games.collect()
    };
    let [known, new] = [games(0), games(1)];
    let directory = Directory::new("copy");
    let path = directory.0.join("games");
    store(&path, &known).unwrap();
    let both = [known, new].concat();
    let copy = || copy_games(&both, &path, &PendingWrite::default()).unwrap();
    let count = both.len() as u64;
    let report = copy();
    assert_eq!((report.added, report.skipped), (count / 2, count / 2));
    assert_holds(&path, &both).unwrap();
    let report = copy();
    assert_eq!((report.added, report.skipped), (0, count));
    assert_holds(&path, &both).unwrap();
}

#[test]
fn a_downloaded_game_is_known_only_if_every_letter_of_its_key_is_the_same() {
    let twins = twins();
    let games = [0, 1].map(|side| -> Vec<Game> {
        let keys = twins.iter().map(|twins| twins[side].as_str());
        // A game with its key in another tag does not count.
        let tags = keys.map(|key| [("GameId", key), ("Site", "x"), ("Result", "1/2-1/2")]);
        tags.map(|tags| game(&tags, None)).collect()
    });
    let directory = Directory::new("download");
    let path = directory.0.join("games");
    let add = |games: &[Game]| {
        let mut batch = PgnBatch::new().unwrap();
        for game in games {
            batch.push_game(game).unwrap();
        }
        let expected = Database::open(&path).ok().map(|database| database.id());
        let key = GameKey(&[
            ("GameId", |id| Some(id.into())),
            ("Site", |site| Some(site.into())),
        ]);
        let added = batch.add_new_to_database(&path, expected, key, |_| Ok(()));
        let added = added.unwrap();
        (added.added, added.skipped, added.left_out)
    };
    let count = twins.len() as u64;
    let both = games.concat();
    assert_eq!(add(&games[0]), (count, 0, 0));
    assert_eq!(add(&both), (count, count, 0));
    assert_holds(&path, &both).unwrap();
    assert_eq!(add(&both), (0, 2 * count, 0));
}

fn zip(path: &Path, names: &[String]) {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (number, name) in names.iter().enumerate() {
        writer.start_file(name, options).unwrap();
        writeln!(writer, "[White \"{number}\"]\n\n1. e4 *").unwrap();
    }
    fs::write(path, writer.finish().unwrap().into_inner()).unwrap();
}

#[test]
fn a_file_in_an_archive_has_a_name_of_at_most_a_kibibyte() {
    let directory = Directory::new("archive");
    let archive = directory.0.join("games.zip");
    let listed = |names: &[String]| -> std::io::Result<Vec<String>> {
        zip(&archive, names);
        let members = zip_pgns(&archive)?;
        Ok(members.into_iter().map(|(name, _)| name).collect())
    };
    let pgn = |letter, bytes| ending_with(letter, bytes) + ".pgn";
    let mut names = vec![".pgn".to_owned(), "\u{a0}.pgn".to_owned()];
    for letter in LETTERS {
        names.push(pgn(letter, letter.len_utf8()));
        names.push(pgn(letter, FIELD - 4));
        let long = pgn(letter, FIELD - 3);
        assert_eq!(long.len(), FIELD + 1);
        assert!(listed(slice::from_ref(&long)).is_err(), "{letter:?}");
    }
    names.extend(TWINS.map(|[_, other]| pgn(other, FIELD - 4)));
    assert_eq!(listed(&names).unwrap(), names);
    // Of two control characters one has two bytes.
    for control in ["\u{7f}", "\u{85}"] {
        assert!(listed(&[format!("a{control}.pgn")]).is_err(), "{control:?}");
    }

    zip(&archive, &names);
    for (number, (name, checksum)) in zip_pgns(&archive).unwrap().into_iter().enumerate() {
        let path = directory.0.join(number.to_string());
        let (member, task) = (Some((name.as_str(), checksum)), PendingWrite::default());
        import_pgn_for_task(&archive, member, &path, &task, |_| Ok(()), || ()).unwrap();
        let game = Database::open(&path)
            .unwrap()
            .game(NonZeroU64::MIN)
            .unwrap();
        assert_eq!(
            game.unwrap().tag("White"),
            Some(number.to_string().as_str())
        );
    }
}

#[test]
fn a_comment_is_found_by_its_words_with_any_space_between_them() {
    // White space and letters of one, two and three bytes, and letters of four.
    let spaces = [
        " ", "\n", "\t", "\r\n", "\u{85}", "\u{a0}", "\u{2003}", "\u{3000}", "  ",
    ];
    let words = ["x", "é", "棋", "あ", "🙂", "xé", "棋🙂", "éあ"];
    let mut random = Random(85);
    let mut texts = |count: usize, words: &[&str]| -> Vec<(String, String)> {
        let mut text = || {
            let mut written = String::new();
            let mut plain = Vec::new();
            for _ in 0..=random.below(4) {
                let word = words[random.below(8)];
                written += word;
                written += spaces[random.below(9)];
                plain.push(word);
            }
            (written, plain.join(" "))
        };
        (0..count).map(|_| text()).collect()
    };
    let comments = texts(300, &words);
    let typed = texts(100, &words);
    let games = comments.iter().map(|(text, _)| game(&[], Some(text)));
    let games: Vec<_> = games.collect();
    let directory = Directory::new("comments");
    let path = directory.0.join("games");
    store(&path, &games).unwrap();
    let mut database = Database::open(&path).unwrap();
    let mut found_some = 0;
    for (written, plain) in typed {
        let query = GameQuery {
            conditions: vec![Condition::Annotations(AnnotationQuery {
                text: written,
                ..AnnotationQuery::default()
            })],
            ..GameQuery::default()
        };
        let found = database.query(&query, None).unwrap().rows;
        let found: Vec<_> = found.iter().map(|row| row.number).collect();
        let expected = (1..)
            .zip(&comments)
            .filter(|(_, (_, text))| text.contains(&plain));
        let expected: Vec<u64> = expected.map(|(number, _)| number).collect();
        found_some += usize::from((1..100).contains(&expected.len()));
        assert_eq!(found, expected, "{query:?}");
    }
    assert!(found_some > 50, "{found_some}");
}
