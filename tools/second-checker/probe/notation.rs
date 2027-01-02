use super::emit;
use std::io::{self, Read};
use zobrist_core::comment::{self, Evaluation, MoveReadings};
use zobrist_core::editor::{self, GameEditor};
use zobrist_core::game::{self, AnnotationSymbol, GameBuilder, Outcome};
use zobrist_core::pgn;
use zobrist_core::rules::ChessPosition;
use zobrist_core::shapes;

pub fn readings(args: &[String]) {
    println!("{}", MoveReadings::default().read_comment(&args[0]));
    let mut readings = MoveReadings::default();
    for (n, text) in readings.visible_comments(args) {
        println!("{n} {text}");
    }
    println!(
        "{} {} {}",
        readings.evaluation.as_deref().unwrap_or("-"),
        readings.clock.as_deref().unwrap_or("-"),
        readings.elapsed.as_deref().unwrap_or("-")
    );
    if let Some(value) = readings
        .evaluation
        .as_deref()
        .and_then(Evaluation::from_reading)
    {
        println!(
            "{value} {} {:.8}",
            value.limited_centipawns(),
            value.winning_chances()
        );
    }
    let (text, marks) = editor::split_comments(args);
    println!("{}", shapes::join(&text, &marks));
    for square in marks.squares() {
        println!("{:?} {}", square.color, square.square);
    }
    for arrow in marks.arrows() {
        println!("{:?} {} {}", arrow.color, arrow.start(), arrow.end());
    }
    for text in args {
        let (text, marks) = shapes::split(text);
        println!("{}", shapes::join(&text, &marks));
    }
}

pub fn parse(kind: &str) {
    let mut input = Vec::new();
    io::stdin().read_to_end(&mut input).unwrap();
    let each = |entry| match entry {
        pgn::Entry::Game {
            game,
            problem,
            left_out,
            ..
        } => {
            assert!(
                problem.is_none() && left_out.is_empty(),
                "{problem:?} {left_out:?}"
            );
            emit(&game, io::stdout());
        }
        pgn::Entry::StrayText { escaped: true, .. } => println!("escaped"),
        other => panic!("{other:?}"),
    };
    match kind {
        "single" => {
            println!("{}", pgn::is_single_game(&input));
            if let Some(read) = pgn::read_single_game(&input) {
                if !read.left_out.is_empty() {
                    println!("left out {}", read.left_out);
                }
                emit(&read.game, io::stdout());
            }
        }
        "file" => pgn::read_games(input.as_slice(), each).unwrap(),
        "export" => pgn::read_export_record(&input, each).unwrap(),
        "complete" => pgn::read_complete_games(input.as_slice(), each).unwrap(),
        _ => panic!(),
    }
}

pub fn build() {
    let mut b = GameBuilder::new(vec![], ChessPosition::default());
    println!("size {}", b.size());
    b.comment("before".to_owned());
    b.play("e4".parse().unwrap()).unwrap();
    b.annotate(AnnotationSymbol::NOVELTY).unwrap();
    b.begin_variation().unwrap();
    b.play_uci("d2d4".parse().unwrap()).unwrap();
    b.end_variation();
    b.comment("reply".to_owned());
    b.play("c5".parse().unwrap()).unwrap();
    b.movetext_comment("[%zobrist before] plan".to_string());
    b.play_uci("c2c3".parse().unwrap()).unwrap();
    println!("{}", b.position().fen());
    let o = zobrist_core::openings::opening_at(b.position()).unwrap();
    println!("{} {}", o.code, o.name);
    let g = b.finish(Outcome::WhiteWin);
    let mut e = GameEditor::new(g);
    while e.forward() {}
    let o = e.opening().unwrap();
    println!("{} {}", o.code, o.name);
    println!(
        "{} {}",
        comment::movetext("text", true),
        comment::movetext("[%zobrist before] word", false)
    );
    println!(
        "{}",
        comment::without_marker("[%zobrist literal] [%zobrist before] word")
    );
    let mut out = Vec::new();
    assert!(
        pgn::write_game_partly(e.game(), &mut out)
            .unwrap()
            .is_none()
    );
    print!("{}", String::from_utf8(out).unwrap());
    emit(e.game(), io::stdout());
}

pub fn dates(text: &str) {
    use zobrist_store::{PgnGameRow, PlayerSearch, SearchText, pgn_eco, pgn_rating, pgn_year};
    let g = pgn::read_single_game(text.as_bytes()).unwrap().game;
    let date = game::played_on(g.tags()).unwrap();
    println!(
        "{date} {:?} {:?} {:?} {:?}",
        game::pgn_year(date),
        pgn_year(date),
        pgn_eco(g.tag("ECO").unwrap()),
        pgn_rating(g.tag("WhiteElo").unwrap())
    );
    let row = PgnGameRow::new(27, &g);
    println!(
        "{} {} {} {} {} {} {:?} {:?} {:?}",
        row.number,
        row.white,
        row.black,
        row.date,
        row.result,
        row.event,
        row.eco,
        row.white_elo,
        row.black_elo
    );
    for text in ["abc", "martin", "Jean Martin"] {
        println!(
            "{} {}",
            SearchText::new(text).is_in(&row.white),
            PlayerSearch::new(text).finds(&row.white)
        );
    }
}
