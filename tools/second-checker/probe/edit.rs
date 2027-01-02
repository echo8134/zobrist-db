use super::emit;
use zobrist_core::comment::Evaluation::{Centipawns, Mate};
use zobrist_core::editor::{EditableTag, GameEditor, MoveSymbol, Place, PositionSymbol};
use zobrist_core::game::{AnnotationSymbol, Game, Outcome};
use zobrist_core::pgn;
use zobrist_core::rules::Coordinates;
use zobrist_core::shapes::{Arrow, Color, ColoredSquare, Shapes};

fn game(text: &str) -> Game {
    pgn::read_single_game(text.as_bytes()).unwrap().game
}

fn place(digits: &str) -> Place {
    Place(digits.bytes().map(|b| usize::from(b - b'0')).collect())
}

fn moves(line: &str) -> Vec<Coordinates> {
    line.split_whitespace()
        .map(|m| m.parse().unwrap())
        .collect()
}

fn state(e: &GameEditor) {
    println!(
        "@{} {} {} {} {:?} {}",
        e.edit_revision(),
        e.can_undo(),
        e.can_redo(),
        e.in_variation(),
        e.place().0,
        e.moves_to_place().len()
    );
    emit(e.game(), std::io::stdout());
}

pub fn run(args: &[String]) {
    let [source, cursor, cmd, arg] = args else {
        panic!()
    };
    let mut e = GameEditor::counting_from(game(source), 71);
    e.go_to(place(cursor)).unwrap();
    let mistake = |editor: &mut GameEditor| {
        editor
            .mark_mistake(
                1,
                MoveSymbol::Blunder,
                &moves("c7c5 g1f3"),
                Some(Centipawns(-38)),
            )
            .unwrap()
    };
    if cmd == "retract" {
        mistake(&mut e);
    }
    state(&e);
    let at = &place("00");
    match cmd.as_str() {
        "play" => e
            .play("g1".parse().unwrap(), "f3".parse().unwrap(), None)
            .unwrap(),
        "add" => assert!(e.add_variation(&moves(arg)).unwrap()),
        "follow" => assert!(e.follow_line(&moves(arg)).unwrap()),
        "insert" => println!("origin {:?}", e.insert_game(&game(arg)).unwrap().unwrap().0),
        "notes" => assert!(e.add_notes(&game(arg)).unwrap()),
        "cite" => {
            let cited = game(arg);
            println!("citation {}", cited.citation());
            assert!(e.cite_game(&cited));
        }
        "start" => e
            .set_start_position(game(arg).start_position().clone())
            .unwrap(),
        "comment" => e.set_comment(arg).unwrap(),
        "after" => e.set_move_comment_at(at, arg).unwrap(),
        "before" => e.set_comment_before_at(at, arg).unwrap(),
        "one" => e.edit_move_comment(at, arg, false, Some(1)).unwrap(),
        "time" => e.set_move_times_at(at, "91:02.30", "00:04.5").unwrap(),
        "clear" => e.set_move_times_at(at, "", "").unwrap(),
        "novelty" => e.mark_novelty(1, arg).unwrap(),
        "mistake" => mistake(&mut e),
        "retract" => e.take_back_mistakes(),
        "group" => e
            .in_one_step(|editor| {
                editor.set_result(Outcome::Draw);
                editor.set_tag(EditableTag::White, arg)
            })
            .unwrap(),
        "eval" => e.record_evaluations(&[Some(Centipawns(123)), None, Some(Mate(-3))]),
        "shapes" => {
            let mut shapes = Shapes::default();
            shapes.add_square(ColoredSquare {
                color: Color::Yellow,
                square: "d4".parse().unwrap(),
            });
            shapes.add_arrow(
                Arrow::new(Color::Blue, "e2".parse().unwrap(), "e4".parse().unwrap()).unwrap(),
            );
            e.set_shapes(&shapes).unwrap();
        }
        "tag" => {
            let (n, value) = arg.split_once(' ').unwrap();
            let tag = [
                EditableTag::Event,
                EditableTag::Site,
                EditableTag::Date,
                EditableTag::Round,
                EditableTag::White,
                EditableTag::Black,
            ][n.parse::<usize>().unwrap()];
            e.set_tag(tag, value).unwrap();
        }
        "result" => e.set_result(Outcome::BlackWin),
        "move" => e
            .set_move_symbol(Some(
                MoveSymbol::from_glyph(AnnotationSymbol(arg.parse().unwrap())).unwrap(),
            ))
            .unwrap(),
        "move-at" => e.set_move_symbol_at(at, None).unwrap(),
        "position" => e
            .set_position_symbol(Some(
                PositionSymbol::from_glyph(AnnotationSymbol(arg.parse().unwrap())).unwrap(),
            ))
            .unwrap(),
        "position-at" => e.set_position_symbol_at(at, None).unwrap(),
        "promote" => e.promote().unwrap(),
        "promote-at" => e.promote_at(&place(arg)).unwrap(),
        "delete" => e.delete_variation().unwrap(),
        "delete-at" => e.delete_variation_at(&place(arg)).unwrap(),
        "truncate" => e.delete_rest(),
        "truncate-at" => e.delete_rest_at(&place(arg)).unwrap(),
        _ => panic!("unknown edit"),
    }
    state(&e);
    assert!(e.undo());
    state(&e);
    assert!(e.redo());
    state(&e);
    emit(&e.into_game(), std::io::stdout());
}

pub fn navigate(source: &str) {
    use zobrist_core::editor::{PlacedStep, board_target};
    use zobrist_core::game::{Move, move_number};

    fn walk(step: PlacedStep<'_>) {
        let s = step.step();
        let Move::Legal(m) = s.node().played() else {
            panic!()
        };
        println!(
            "walk {:?} {} {} {} {} {}",
            step.place().0,
            move_number(s.position_before()),
            s.notation(),
            board_target(m),
            s.position_after().fullmoves(),
            s.variations().count()
        );
        for v in step.variations() {
            for child in v {
                walk(child);
            }
        }
    }

    let mut e = GameEditor::new(game(source));
    for step in e.walk() {
        walk(step);
    }
    assert!(e.has_next_move() && !e.back() && !e.undo());
    e.go_to(place("01")).unwrap();
    assert!(e.forward() && !e.forward() && !e.has_next_move());
    println!("board {}", e.position().fen());
    assert!(e.back());
    println!("comment {}", e.comment().0);
    emit(&e.branch_off(vec![]).unwrap(), std::io::stdout());
    e.set_result(Outcome::Draw);
    assert!(e.forget_last_change() && !e.forget_last_change());
    e.set_tag(EditableTag::Event, "old").unwrap();
    e.set_tag(EditableTag::Black, "new").unwrap();
    assert!(e.undo());
    assert!(e.go_to(place("09")).is_err());
    assert!(e.follow_line(&moves("g1f3 a8a1")).is_err());
    assert!(e.set_move_times_at(&place("0"), "03:05", "99:99").is_err());
    assert!(e.set_tag(EditableTag::Date, "2020.13.02").is_err());
    assert!(
        e.in_one_step(|editor| {
            editor.set_result(Outcome::WhiteWin);
            editor.set_comment("bad }")
        })
        .is_err()
    );
    state(&e);
    e.set_tag(EditableTag::White, "different").unwrap();
    assert!(!e.redo() && e.undo() && e.undo() && !e.undo() && e.redo() && e.redo());
    state(&e);
}
