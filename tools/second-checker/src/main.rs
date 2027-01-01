//! An oracle with no dependency on either library crate. Only the probe links them.
mod disk;
mod generated;
mod search;

use pgn_reader::{Nag, Outcome, RawComment, RawTag, Reader, SanPlus, Skip, Visitor};
use shakmaty::{
    CastlingMode, Chess, EnPassantMode, Move, Position, fen::Fen, san::San, uci::UciMove,
};
use std::io::{BufRead, BufReader};
use std::ops::ControlFlow::{self, Continue};
use std::{env, fs, str};

type Tags = Vec<(String, String)>;

fn tag<'a>(tags: &'a Tags, name: &str) -> &'a str {
    tags.iter().find(|(k, _)| k == name).map_or("", |(_, v)| v)
}

fn start(fen: &str, chess960: bool) -> Chess {
    let mode = if chess960 {
        CastlingMode::Chess960
    } else {
        CastlingMode::Standard
    };
    fen.parse::<Fen>()
        .unwrap()
        .into_position(mode)
        .or_else(|e| e.ignore_too_much_material())
        .unwrap()
}

fn fen(p: &Chess) -> String {
    Fen::from_position(p, EnPassantMode::Always).to_string()
}

#[derive(Debug, PartialEq)]
enum Token {
    Play(Option<Move>),
    Note(String),
    Symbol(u8),
    Begin,
    End,
}

#[derive(Debug)]
struct Game {
    tags: Tags,
    initial: Chess,
    chess960: bool,
    result: String,
    tokens: Vec<Token>,
}

impl Game {
    // Unlike position searches, game comparisons include clocks and non-capturable ep squares.
    fn check(&self, n: usize, actual: &Game) {
        assert_eq!(self.tags, actual.tags, "disk tags for game {n}");
        assert_eq!(self.chess960, actual.chess960, "disk variant for game {n}");
        assert_eq!(
            fen(&self.initial),
            fen(&actual.initial),
            "disk FEN for game {n}"
        );
        assert_eq!(self.result, actual.result, "disk result for game {n}");
        assert_eq!(
            self.tokens, actual.tokens,
            "disk moves or annotations for game {n}"
        );
    }

    fn check_api(&self, n: usize, lines: &mut impl Iterator<Item = std::io::Result<String>>) {
        let mut next = || lines.next().expect("short library response").unwrap();
        assert_eq!(
            self.chess960.to_string(),
            next(),
            "API variant for game {n}"
        );
        assert_eq!(
            fen(&self.initial),
            fen(&start(&next(), self.chess960)),
            "API FEN for game {n}"
        );
        assert_eq!(format!("{:?}", self.tags), next(), "API tags for game {n}");
        assert_eq!(self.result, next(), "API result for game {n}");
        for token in &self.tokens {
            let item = match token {
                Token::Play(Some(m)) => UciMove::from_chess960(*m).to_string(),
                Token::Play(None) => "--".into(),
                Token::Note(s) => match s.strip_prefix("[%zobrist before] ") {
                    Some(text) => format!("before {text:?}"),
                    None => format!("{:?}", s.strip_prefix("[%zobrist literal] ").unwrap_or(s)),
                },
                Token::Symbol(n) => format!("${n}"),
                Token::Begin => "(".into(),
                Token::End => ")".into(),
            };
            assert_eq!(item, next(), "API move or annotation for game {n}");
        }
        assert_eq!("end", next(), "API end of game {n}");
    }
}

// One cursor per line. A variation starts *before* the most recent move.
#[derive(Clone)]
struct Cursor {
    pos: Chess,
    before: Option<Chess>,
}

impl Cursor {
    fn new(pos: Chess) -> Self {
        Self { pos, before: None }
    }

    fn play(&mut self, mv: Option<Move>) {
        self.before = Some(self.pos.clone());
        if let Some(m) = mv {
            self.pos.play_unchecked(m);
        } else {
            self.pos = self
                .pos
                .clone()
                .swap_turn()
                .or_else(|e| e.ignore_too_much_material())
                .unwrap();
        }
    }

    fn branch(&self) -> Self {
        Self::new(self.before.clone().expect("variation without a move"))
    }
}

struct Pgn;
struct Parsing {
    game: Game,
    lines: Vec<Cursor>,
    partial: Vec<u8>,
}

impl Visitor for Pgn {
    type Tags = Tags;
    type Movetext = Parsing;
    type Output = Game;

    fn begin_tags(&mut self) -> ControlFlow<Game, Tags> {
        Continue(Vec::new())
    }

    fn tag(&mut self, tags: &mut Tags, name: &[u8], value: RawTag<'_>) -> ControlFlow<Game> {
        tags.push((
            str::from_utf8(name).unwrap().to_owned(),
            value.decode_utf8().unwrap().into_owned(),
        ));
        Continue(())
    }

    fn begin_movetext(&mut self, tags: Tags) -> ControlFlow<Game, Parsing> {
        // The old Fischerandom fixture names its mode even after the last
        // castling right is gone. Otherwise derive the mode from the FEN.
        let initial = match tag(&tags, "FEN") {
            "" => Chess::default(),
            s => {
                let fen = s.parse::<Fen>().unwrap();
                let mode = if tag(&tags, "Variant") == "Fischerandom" {
                    CastlingMode::Chess960
                } else {
                    CastlingMode::detect(fen.as_setup())
                };
                fen.into_position(mode)
                    .or_else(|e| e.ignore_too_much_material())
                    .unwrap()
            }
        };
        let chess960 = initial.castles().mode().is_chess960();
        Continue(Parsing {
            lines: vec![Cursor::new(initial.clone())],
            game: Game {
                tags,
                initial,
                chess960,
                result: String::new(),
                tokens: Vec::new(),
            },
            partial: Vec::new(),
        })
    }

    fn san(&mut self, p: &mut Parsing, san: SanPlus) -> ControlFlow<Game> {
        let line = p.lines.last_mut().unwrap();
        let mv = (san.san != San::Null).then(|| {
            san.san
                .to_move(&line.pos)
                .unwrap_or_else(|e| panic!("{san} in {}: {e} {:?}", fen(&line.pos), p.game.tags))
        });
        p.game.tokens.push(Token::Play(mv));
        line.play(mv);
        Continue(())
    }

    fn nag(&mut self, p: &mut Parsing, nag: Nag) -> ControlFlow<Game> {
        p.game.tokens.push(Token::Symbol(nag.0));
        Continue(())
    }

    fn partial_comment(&mut self, p: &mut Parsing, note: RawComment<'_>) -> ControlFlow<Game> {
        p.partial.extend(note.as_bytes());
        Continue(())
    }

    fn comment(&mut self, p: &mut Parsing, note: RawComment<'_>) -> ControlFlow<Game> {
        p.partial.extend(note.as_bytes());
        let text = str::from_utf8(&p.partial).unwrap().trim().to_owned();
        p.game.tokens.push(Token::Note(text));
        p.partial.clear();
        Continue(())
    }

    fn begin_variation(&mut self, p: &mut Parsing) -> ControlFlow<Game, Skip> {
        p.lines.push(p.lines.last().unwrap().branch());
        p.game.tokens.push(Token::Begin);
        Continue(Skip(false))
    }

    fn end_variation(&mut self, p: &mut Parsing) -> ControlFlow<Game> {
        assert!(p.lines.len() > 1);
        p.lines.pop();
        p.game.tokens.push(Token::End);
        Continue(())
    }

    fn outcome(&mut self, p: &mut Parsing, result: Outcome) -> ControlFlow<Game> {
        assert!(p.game.result.is_empty());
        p.game.result = result.to_string();
        Continue(())
    }

    fn end_game(&mut self, p: Parsing) -> Game {
        assert_eq!(p.lines.len(), 1);
        assert!(p.partial.is_empty() && !p.game.result.is_empty());
        let mut game = p.game;
        // A trailing comment after the last variation belongs to the last
        // move. Store serializes that move's comments before its branches.
        let tokens = &mut game.tokens;
        let mut end = tokens.len();
        while end > 0 && matches!(tokens[end - 1], Token::Note(_)) {
            end -= 1;
        }
        if end < tokens.len() && end > 0 && tokens[end - 1] == Token::End {
            let mut first = end;
            while first > 0 && tokens[first - 1] == Token::End {
                let mut depth = 1;
                first -= 1;
                while depth > 0 {
                    first -= 1;
                    match tokens[first] {
                        Token::Begin => depth -= 1,
                        Token::End => depth += 1,
                        _ => (),
                    }
                }
            }
            tokens[first..].rotate_left(end - first);
        }
        game
    }
}

fn main() {
    let args: Vec<_> = env::args().collect();
    if args[1] == "trees" {
        return generated::trees(args[2].parse().unwrap());
    }
    let mut source = Reader::build(fs::File::open(&args[1]).unwrap())
        .set_supported_tag_line_length(1 << 18)
        .finish();
    let mut games = Vec::new();
    while let Some(game) = source.read_game(&mut Pgn).unwrap() {
        games.push(game);
    }
    assert_eq!(
        games.len(),
        args[2].parse::<usize>().unwrap(),
        "PGN game count"
    );
    if args[3] == "facts" {
        return generated::facts(&games);
    }
    if args[3] == "api" {
        return check_api(&games, &args[4]);
    }
    let file = fs::read(&args[3]).unwrap();
    let backup = match args[7].as_str() {
        "backup" => true,
        "ordinary" => false,
        _ => panic!("missing database kind"),
    };
    let layout = disk::check(&file, &games, args[4].parse().unwrap(), backup);
    if let Some(export) = args.get(8) {
        let mut written = Reader::build(fs::File::open(export).unwrap())
            .set_supported_tag_line_length(1 << 18)
            .finish();
        for (i, game) in games.iter().enumerate() {
            game.check(i + 1, &written.read_game(&mut Pgn).unwrap().unwrap());
        }
        assert!(written.read_game(&mut Pgn).unwrap().is_none());
    }
    check_api(&games, &args[5]);
    let counts = search::plan(&games, &args[6]);
    println!("{} {layout} {counts}", games.len());
}

fn check_api(games: &[Game], path: &str) {
    let mut lines = BufReader::new(fs::File::open(path).unwrap()).lines();
    for (i, game) in games.iter().enumerate() {
        game.check_api(i + 1, &mut lines);
    }
    assert!(lines.next().is_none(), "extra games returned");
}
