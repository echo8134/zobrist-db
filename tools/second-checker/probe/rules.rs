use zobrist_core::editor::GameEditor;
use zobrist_core::position::PositionDraft;
use zobrist_core::rules::*;
use zobrist_core::{ending::Ending, game, pgn};

pub fn board() {
    println!(
        "{} {} {}",
        game::MAX_GAME_SIZE,
        game::MAX_VARIATION_DEPTH,
        zobrist_store::FORMAT_VERSION
    );
    for color in Color::BOTH {
        println!(
            "{} {} {} {} {}",
            color.letter(),
            color.other().letter(),
            color.choose(1, 2),
            color.home_rank(),
            color.pawn_rank()
        );
    }
    for p in Piece::ALL {
        println!(
            "{p:?} {} {:?}",
            p.letter(),
            Piece::from_letter(p.letter().to_ascii_lowercase()).unwrap()
        );
    }
    for i in 0..64 {
        let s = Square::from_index(i).unwrap();
        let rank = Squares::on_rank(i / 8);
        let one = Squares::only(s);
        let mask = Squares::from_bits(1 << i);
        println!(
            "{} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}",
            s,
            Square::at(i % 8, i / 8).unwrap(),
            s.file(),
            s.rank(),
            s.index(),
            one.bits(),
            mask.bits(),
            rank.bits(),
            rank.first().unwrap(),
            rank.last().unwrap(),
            rank.count(),
            Squares::DARK.contains(s),
            rank.meets(one),
            rank.without(mask).bits(),
            Squares::NONE.is_empty(),
            Squares::ALL.count(),
            rank.into_iter()
                .map(|sq| sq.to_string())
                .collect::<String>()
        );
    }
    let mut board = Board::empty();
    println!("{board}");
    let a = "a1".parse().unwrap();
    board.put(a, Color::White, Piece::Queen);
    board.put("h8".parse().unwrap(), Color::Black, Piece::Knight);
    println!(
        "{} {} {} {} {} {} {:?}",
        board,
        board.mirrored(),
        board.occupied().bits(),
        board.of(Color::Black).bits(),
        board.all(Piece::Queen).bits(),
        board.pieces(Color::White, Piece::Knight).bits(),
        board.at(a).unwrap()
    );
    board.clear(a);
    println!("{board}");
    let start = WrittenPosition::start();
    let mut pos = start.check(start.castling_rules(), &[]).unwrap();
    let mut legal: Vec<_> = pos
        .legal_moves()
        .into_iter()
        .map(|m| Coordinates::of(m, CastlingRules::Standard).to_string())
        .collect();
    legal.sort();
    println!("{}", legal.join(" "));
    println!(
        "{} {} {} {} {} {:?} {}",
        start.board,
        start.turn.letter(),
        start.castling_rooks.bits(),
        start.halfmoves,
        start.fullmoves,
        start.en_passant,
        pos.reached_from("e2".parse().unwrap()).bits()
    );
    pos.play(
        pos.legal_move("e2".parse().unwrap(), "e4".parse().unwrap(), None)
            .unwrap(),
    );
    println!(
        "{} {} {} {} {} {} {}",
        pos.board(),
        pos.turn().letter(),
        pos.castling_rooks().bits(),
        pos.halfmoves(),
        pos.fullmoves(),
        pos.epd(),
        pos.passed().unwrap().fen()
    );
    for text in [
        "4k3/8/8/8/8/8/8/4K3_w_-_-_62_200",
        "4k3/8/8/8/8/8/8/4K3[pN] w - - 0 1",
        "4k3/8/8/8/8/8/8/4K3 b - - 2+3 4 9",
    ] {
        println!("{}", text.parse::<WrittenPosition>().unwrap());
    }
    let draft = PositionDraft::from_fen("r3k2r/8/8/8/3P4/8/8/R3K2R b Qk d3 0 43").unwrap();
    println!(
        "{} {} {} {:?} {}",
        draft.fen,
        draft.pieces,
        draft.turn.letter(),
        draft.castling,
        draft.en_passant.unwrap()
    );
    println!(
        "{}",
        PositionDraft::from_fields(
            &draft.pieces,
            Color::White,
            [true, false, false, true],
            None
        )
        .unwrap()
        .fen
    );
}

pub fn state(text: &str) {
    let g = pgn::read_single_game(text.as_bytes()).unwrap().game;
    for step in g.steps() {
        let game::Move::Legal(m) = step.node().played() else {
            panic!()
        };
        let p = step.position_before();
        let san = WrittenMove::of(p, m);
        let uci = Coordinates::of(m, p.castling_rules());
        println!(
            "{} {} {} {} {} {:?} {:?} {} {:?} {} {}",
            p.notation(m),
            san,
            uci,
            Coordinates::of(san.to_move(p).unwrap(), p.castling_rules()),
            WrittenMove::of(p, uci.to_move(p).unwrap()),
            m.piece(),
            m.captured(),
            m.is_en_passant(),
            m.castling(),
            m.king_target().map_or("-".to_owned(), |s| s.to_string()),
            p.en_passant().map_or("-".to_owned(), |s| s.to_string())
        );
    }
    let mut e = GameEditor::new(g);
    while e.forward() {}
    let p = e.position();
    println!(
        "{} {} {} {} [{}]",
        p.in_check(),
        p.is_checkmate(),
        p.is_stalemate(),
        p.is_insufficient_material(),
        p.check_mark()
    );
    let ending = Ending::after(e.game().start_position(), &e.moves_to_place());
    println!(
        "{:?} {:?} {}",
        e.ending(),
        ending,
        ending.map_or("*", |end| end.outcome().as_str())
    );
}
