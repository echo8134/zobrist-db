//! An editor beside its model, and the comparison of the two.

use std::collections::BTreeMap;
use std::fmt::Debug;

use zobrist_core::editor::{GameEditor, PlacedStep};
use zobrist_core::ending::Ending;
use zobrist_core::game::{Game, MAX_VARIATION_DEPTH, Move, Tag};
use zobrist_core::openings::opening_at;
use zobrist_core::pgn::{read_single_game, write_game};
use zobrist_core::rules::{CastlingRules, ChessPosition, Coordinates};
use zobrist_core::shapes::{Color, Shapes};

use crate::comments::LIMIT;
use crate::edits::Edit;
use crate::model::{Content, Model, Node, Spot, after};
use crate::random::Random;
use crate::{Kind, Step, reader};

/// What has to be in the games that are written as PGN and read again.
pub const WRITTEN: [&str; 14] = [
    "no move",
    "a variation",
    "a variation on a first move",
    "a comment before a move",
    "a comment behind a move",
    "several comments behind a move",
    "a comment without text",
    "a comment without text before a move",
    "a symbol",
    "a shape",
    "a clock",
    "a passed turn",
    "a set-up position",
    "castling by the rules of Chess960",
];

/// The comments that have to be in the long games as PGN, and how long they are there.
pub const FULL: [(&str, usize); 3] = [
    ("a full comment", LIMIT),
    (
        "a full comment before a move",
        "[%zobrist before] ".len() + LIMIT,
    ),
    (
        "a full comment that begins like a mark",
        "[%zobrist literal] ".len() + LIMIT,
    ),
];

/// How often something happened to an edit.
pub type Tally = BTreeMap<(String, String), usize>;

/// An editor beside its model, and what happened to them.
pub struct Session {
    pub editor: GameEditor,
    pub model: Model,
    /// Other games to insert, to add as notes and to cite.
    pub others: Vec<Game>,
    /// The edits with what they chose.
    pub story: Vec<String>,
    pub tally: Tally,
    /// Whether the edits write comments that are as long as possible.
    pub is_long: bool,
}

/// Says what differs, if anything does.
pub fn same<T: Debug + PartialEq>(what: &str, editor: &T, model: &T) -> Result<(), String> {
    if editor == model {
        return Ok(());
    }
    let [editor, model] = [format!("{editor:?}"), format!("{model:?}")];
    let pairs = editor.bytes().zip(model.bytes());
    let equal = pairs.take_while(|(left, right)| left == right).count();
    let [editor, model] = [editor, model].map(|text| {
        let from = if text.len() > LIMIT { equal } else { 0 };
        shortened(&text[text.floor_char_boundary(from.saturating_sub(200))..])
    });
    Err(format!("{what}\n  editor: {editor}\n  model:  {model}"))
}

/// The text as a report shows it, which leaves out most of a very long one.
pub fn shortened(text: &str) -> String {
    if text.len() < LIMIT / 2 {
        return text.to_owned();
    }
    let start = &text[..text.floor_char_boundary(400)];
    format!("{start}… ({} bytes)", text.len())
}

pub fn shape_names(shapes: &Shapes) -> Vec<String> {
    let letter = |color: Color| match color {
        Color::Green => 'G',
        Color::Red => 'R',
        Color::Yellow => 'Y',
        Color::Blue => 'B',
    };
    let squares = shapes.squares().iter();
    let squares = squares.map(|shape| format!("{}{}", letter(shape.color), shape.square));
    let arrows = shapes.arrows().iter();
    let arrows =
        arrows.map(|shape| format!("{}{}{}", letter(shape.color), shape.start(), shape.end()));
    squares.chain(arrows).collect()
}

fn walked<'game>(
    line: impl Iterator<Item = PlacedStep<'game>>,
    places: &mut Vec<(Vec<usize>, Move)>,
) {
    for placed in line {
        places.push((placed.place().0, placed.step().node().played()));
        for variation in placed.variations() {
            walked(variation, places);
        }
    }
}

impl Session {
    pub fn new(game: Game, others: Vec<Game>, kind: Kind) -> Self {
        Self {
            model: Model::new(Content::of(&game), 0),
            editor: GameEditor::new(game),
            others,
            story: Vec::new(),
            tally: Tally::new(),
            is_long: kind == Kind::Long,
        }
    }

    pub fn count(&mut self, what: &str, outcome: &str) {
        let key = (what.to_owned(), outcome.to_owned());
        *self.tally.entry(key).or_default() += 1;
    }

    /// Makes an edit and compares everything afterwards.
    pub fn take(&mut self, step: Step) -> Result<(), String> {
        let mut random = Random(step.seed);
        let revision = self.model.revision;
        let (current, place) = (self.model.now.current, self.model.now.place());
        let [editor, model] = self.make(step.edit, &mut random)?;
        same("answer", &editor, &model)?;
        let outcome = match editor.strip_prefix("Err(") {
            Some(error) => error.trim_matches(['"', ')']),
            None if self.model.revision != revision => "changed",
            None if editor == "false" && step.edit.is_navigation() => "false",
            None => "kept",
        };
        self.count(&format!("{:?}", step.edit), outcome);
        if outcome == "changed" && current.is_some() && self.model.now.current == current {
            // The same move can have another place now.
            let now = self.model.now.place();
            let mut shifts = place.iter().zip(&now).map(|(old, new)| old.abs_diff(*new));
            match shifts.find(|shift| *shift > 0) {
                Some(1) => self.count(&format!("{:?}", step.edit), "shifted"),
                Some(_) => self.count(&format!("{:?}", step.edit), "shifted-far"),
                None => {}
            }
        }
        self.compare()?;
        if random.below(6) == 0 {
            self.compare_written()?;
        }
        Ok(())
    }

    /// Undoes everything, makes it again and undoes it once more.
    pub fn unwind(&mut self) -> Result<(), String> {
        for edit in [Edit::Undo, Edit::Redo, Edit::Undo] {
            loop {
                let [editor, model] = self.make(edit, &mut Random(0))?;
                same("answer", &editor, &model)?;
                self.compare()?;
                if editor == "false" {
                    break;
                }
            }
            self.compare_written()?;
        }
        Ok(())
    }

    /// Compares all that the editor tells with the model.
    pub fn compare(&mut self) -> Result<(), String> {
        let (editor, model) = (&self.editor, &mut self.model);
        same("game", &Content::of(editor.game()), &model.now.game)?;
        same("place", &editor.place().0, &model.now.place())?;
        let moves = model.now.game.moves_to(model.now.current);
        same("moves", &editor.moves_to_place(), &moves)?;
        let mut position = model.now.game.start.clone();
        let mut opening = opening_at(&position);
        for &played in &moves {
            position = after(&position, played);
            opening = opening_at(&position).or(opening);
        }
        same("position", editor.position(), &position)?;
        let named = editor.opening().map(|opening| format!("{opening:?}"));
        same(
            "opening",
            &named,
            &opening.map(|opening| format!("{opening:?}")),
        )?;
        let ending = Ending::after(&model.now.game.start, &moves);
        same("ending", &editor.ending(), &ending)?;
        same("revision", &editor.edit_revision(), &model.revision)?;
        same("can undo", &editor.can_undo(), &!model.earlier.is_empty())?;
        same("can redo", &editor.can_redo(), &!model.undone.is_empty())?;
        let (text, shapes) = editor.comment();
        let shapes = shape_names(&shapes);
        let (shown, mut drawn) = model.comment();
        // The library gives the squares before the arrows.
        drawn.sort_by_key(String::len);
        same("comment", &(text, shapes), &(shown, drawn))?;
        let has_next = model.now.game.following(model.now.current).is_some();
        same("next move", &editor.has_next_move(), &has_next)?;
        let in_variation = editor.place().0.iter().any(|&choice| choice != 0);
        same("in variation", &editor.in_variation(), &in_variation)
    }

    /// Compares what is made from the whole game: its PGN, the walk and a game that branches off.
    pub fn compare_written(&mut self) -> Result<(), String> {
        let expected = &self.model.now.game;
        let mut walk = Vec::new();
        walked(self.editor.walk(), &mut walk);
        let mut places: Vec<_> = expected
            .spots()
            .into_iter()
            .map(|s| (s.place, s.played))
            .collect();
        walk.sort_by(|left, right| left.0.cmp(&right.0));
        places.sort_by(|left, right| left.0.cmp(&right.0));
        same("walk", &walk, &places)?;

        let tags = vec![("Event".to_owned(), "New".to_owned())];
        let new = vec![Tag {
            name: "Event".to_owned(),
            value: "New".to_owned(),
        }];
        let branch = self.editor.branch_off(new).map(|game| Content::of(&game));
        same("branch", &branch, &Ok(self.model.branch_off(&tags)))?;

        let mut pgn = Vec::new();
        write_game(self.editor.game(), &mut pgn).map_err(|error| format!("export: {error}"))?;
        let pgn = String::from_utf8(pgn).unwrap();
        same("PGN in a plain reader", &reader::read(&pgn), expected)?;
        let again = read_single_game(pgn.as_bytes()).map(|game| Content::of(&game));
        same("PGN in the library", &again.as_ref(), &Some(expected))?;

        let comments = pgn.split('{').filter_map(|text| text.split_once('}'));
        let lengths: Vec<usize> = comments.map(|(comment, _)| comment.len()).collect();
        let mut seen: Vec<&str> = FULL
            .into_iter()
            .filter(|(_, length)| lengths.contains(length))
            .map(|(what, _)| what)
            .collect();
        let chess960 = expected.start.castling_rules() == CastlingRules::Chess960;
        let castles = |played: Move| matches!(played, Move::Legal(one) if one.castling().is_some());
        let all: Vec<_> = expected.spots();
        let nodes: Vec<_> = all
            .iter()
            .filter_map(|spot| expected.node(spot.id))
            .collect();
        let has = |found: &dyn Fn(&Node) -> bool| nodes.iter().any(|node| found(node));
        let contains =
            |text: &str| has(&|node| node.after.iter().any(|comment| comment.contains(text)));
        let first = expected.moves.first();
        let varied = |node: &Node| !node.variations.is_empty();
        for (is_there, what) in [
            nodes.is_empty(),
            has(&varied),
            has(&|node| node.variations.iter().any(|line| varied(&line[0])))
                || first.is_some_and(varied),
            has(&|node| !node.before.is_empty()),
            has(&|node| !node.after.is_empty()),
            has(&|node| node.after.len() > 1),
            expected.comments.iter().any(String::is_empty),
            has(&|node| node.before.iter().any(String::is_empty)),
            has(&|node| !node.symbols.is_empty()),
            contains("[%cal G"),
            contains("[%clk 1"),
            has(&|node| node.played == Move::Null),
            expected.start != ChessPosition::default(),
            chess960 && has(&|node| castles(node.played)),
        ]
        .into_iter()
        .zip(WRITTEN)
        {
            if is_there {
                seen.push(what);
            }
        }
        for what in seen {
            self.count("written", what);
        }
        Ok(())
    }

    /// A place of the game, or now and then one that it does not have.
    pub fn choose_place(&self, random: &mut Random) -> Vec<usize> {
        let game = &self.model.now.game;
        let (mut spots, current) = (game.spots(), self.model.now.place());
        let is_deep = spots.len() > MAX_VARIATION_DEPTH && random.below(2) == 0;
        match random.below(20) {
            _ if is_deep => {
                let deepest = game.depth();
                spots.retain(|spot| spot.depth() == deepest);
            }
            0 => spots.clear(),
            1 => spots.truncate(4),
            2..5 => spots.retain(|spot| spot.place == current),
            5..9 => {
                // The moves beside the way to the current place.
                let is_beside = |place: &[usize]| {
                    let parent = &place[..place.len() - 1];
                    current.starts_with(parent) && !current.starts_with(place)
                };
                spots.retain(|spot| is_beside(&spot.place));
            }
            9..12 => {
                let has_comment = |id| game.node(id).is_some_and(|node| !node.after.is_empty());
                spots.retain(|spot| has_comment(spot.id));
            }
            12..14 => spots.retain(|spot| spot.depth() > 0),
            14..18 => {
                let suggested = self.model.now.suggested();
                spots.retain(|spot| suggested.is_empty() || suggested.contains(&spot.id));
            }
            _ => {}
        }
        let count = u16::try_from(spots.len()).unwrap();
        let chosen = spots.get(random.below(count.max(1)));
        let mut place = chosen.map_or_else(Vec::new, |spot| spot.place.clone());
        if random.below(8) == 0 {
            place.push(random.below(4));
        }
        place
    }

    /// A move for this position, often one of a few so that games share moves, and seldom one
    /// that is not legal.
    pub fn choose_move(position: &ChessPosition, random: &mut Random) -> Coordinates {
        let moves = position.legal_moves();
        if moves.is_empty() || random.below(24) == 0 {
            return ["0000", "e1e8", "a1a1", "a7a8k"][random.below(4)]
                .parse()
                .unwrap();
        }
        let few = if random.below(3) == 0 { moves.len() } else { 3 };
        let count = u16::try_from(few.min(moves.len())).unwrap();
        let chosen = moves[moves.len() - 1 - random.below(count)];
        let rules = [position.castling_rules(), CastlingRules::Chess960][random.below(2)];
        Coordinates::of(chosen, rules)
    }

    /// Moves from the current place. They follow the game for a while and then go on.
    pub fn choose_line(&self, from: Option<usize>, random: &mut Random) -> Vec<Coordinates> {
        let game = &self.model.now.game;
        let mut position = game.position_after(from);
        let mut known = Some(from);
        let mut line = Vec::new();
        for _ in 0..random.below(6) {
            let replies = known.map_or_else(Vec::new, |known| game.replies(known));
            let reply = replies.get(random.below(5)).copied();
            let coordinates = match reply {
                Some((id, Move::Legal(chess_move))) => {
                    known = Some(Some(id));
                    Coordinates::of(chess_move, position.castling_rules())
                }
                Some((_, Move::Null)) | None => {
                    known = None;
                    Self::choose_move(&position, random)
                }
            };
            line.push(coordinates);
            let Some(chess_move) = coordinates.to_move(&position) else {
                break;
            };
            position.play(chess_move);
        }
        line
    }

    /// Another game, or the same game as it was some edits ago.
    pub fn choose_game(&mut self, random: &mut Random) -> Game {
        let count = u16::try_from(self.others.len()).unwrap();
        let chosen = self.others[random.below(count)].clone();
        if random.below(2) == 0 {
            let index = random.below(count);
            self.others[index] = self.editor.game().clone();
        }
        chosen
    }

    /// Every other time the place of a move that has something which the edit can change, as far
    /// as there is one.
    pub fn choose_place_with(
        &self,
        random: &mut Random,
        has_it: impl Fn(&Spot, &Node) -> bool,
    ) -> Vec<usize> {
        let game = &self.model.now.game;
        let mut spots = game.spots();
        spots.retain(|spot| game.node(spot.id).is_some_and(|node| has_it(spot, node)));
        let count = u16::try_from(spots.len()).unwrap();
        if count == 0 || random.below(2) == 0 {
            return self.choose_place(random);
        }
        spots[random.below(count)].place.clone()
    }

    /// The current place, which has methods of its own, or any other.
    pub fn choose_target(
        &self,
        random: &mut Random,
        has_it: impl Fn(&Spot, &Node) -> bool,
    ) -> (bool, Vec<usize>) {
        if random.below(3) == 0 {
            (true, self.model.now.place())
        } else {
            (false, self.choose_place_with(random, has_it))
        }
    }
}
