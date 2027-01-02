//! A game and its editor, written as plainly as possible and without any code of the editor.
//! Every move has a number of its own, and the current place is the number of a move. Whatever an
//! edit does to the tree, the place is found again by looking through the whole game.

use std::{mem, slice};

use zobrist_core::comment::Evaluation;
use zobrist_core::editor::{
    AddNotesError, AnnotationError, EditVariationError, InsertGameError, NoSuchPlace, PlayError,
    TagError,
};
use zobrist_core::game::{Game, MAX_VARIATION_DEPTH, MainLine, Move, Outcome};
use zobrist_core::rules::{ChessPosition, Coordinates, WrittenPosition};

use crate::comments::{self, Kind, LIMIT};

/// The tags that the editor can set, in the order of the PGN roster.
pub const ROSTER: [&str; 6] = ["Event", "Site", "Date", "Round", "White", "Black"];

pub type Line = Vec<Node>;

#[derive(Clone, Debug)]
pub struct Node {
    /// Names the move within the model. The editor knows nothing of it.
    pub id: usize,
    pub played: Move,
    pub symbols: Vec<u8>,
    pub before: Vec<String>,
    pub after: Vec<String>,
    pub variations: Vec<Line>,
}

impl PartialEq for Node {
    fn eq(&self, other: &Self) -> bool {
        self.played == other.played
            && self.symbols == other.symbols
            && self.before == other.before
            && self.after == other.after
            && self.variations == other.variations
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Content {
    pub tags: Vec<(String, String)>,
    pub start: ChessPosition,
    /// The comments of a game without moves.
    pub comments: Vec<String>,
    pub moves: Line,
    pub result: Outcome,
}

/// Where a move stands: the variations to enter on the way, each with the index of the move that
/// it replaces and its own index there, and then the index of the move in that line.
#[derive(Clone, Debug, Default)]
struct Address {
    turns: Vec<(usize, usize)>,
    index: usize,
}

/// A move with the way to it.
#[derive(Clone, Debug)]
pub struct Spot {
    pub id: usize,
    pub played: Move,
    /// The choices that reach the move, as [`zobrist_core::editor::Place`] counts them.
    pub place: Vec<usize>,
    /// The moves before it, from the start of the game.
    pub way: Vec<usize>,
    address: Address,
}

impl Spot {
    /// How many variations are around the move.
    pub fn depth(&self) -> usize {
        self.address.turns.len()
    }
}

impl Content {
    pub fn of(game: &Game) -> Self {
        fn line(nodes: &zobrist_core::game::Line, next: &mut usize) -> Line {
            let mut moves = Vec::new();
            for node in nodes.nodes() {
                *next += 1;
                moves.push(Node {
                    id: *next,
                    played: node.played(),
                    symbols: node.annotation_symbols().iter().map(|s| s.0).collect(),
                    before: node.comments_before().to_vec(),
                    after: node.comments_after().to_vec(),
                    variations: node
                        .variations()
                        .iter()
                        .map(|one| line(one, next))
                        .collect(),
                });
            }
            moves
        }
        let (comments, moves) = match game.main_line() {
            MainLine::Empty { comments } => (comments.clone(), Vec::new()),
            MainLine::Moves(main) => (Vec::new(), line(main, &mut 0)),
        };
        let tags = game.tags().iter();
        Self {
            tags: tags.map(|t| (t.name.clone(), t.value.clone())).collect(),
            start: game.start_position().clone(),
            comments,
            moves,
            result: game.result(),
        }
    }

    fn line(&self, turns: &[(usize, usize)]) -> &Line {
        turns.iter().fold(&self.moves, |line, &(index, slot)| {
            &line[index].variations[slot]
        })
    }

    fn line_mut(&mut self, turns: &[(usize, usize)]) -> &mut Line {
        turns.iter().fold(&mut self.moves, |line, &(index, slot)| {
            &mut line[index].variations[slot]
        })
    }

    /// Every move of the game, and so every place but the start.
    pub fn spots(&self) -> Vec<Spot> {
        let mut spots = Vec::new();
        collect_spots(&self.moves, &Address::default(), &[], &[], &mut spots);
        spots
    }

    pub fn spot(&self, id: usize) -> Option<Spot> {
        self.spots().into_iter().find(|spot| spot.id == id)
    }

    /// The number of the move at this place. The start has none.
    pub fn at(&self, place: &[usize]) -> Result<Option<usize>, NoSuchPlace> {
        if place.is_empty() {
            return Ok(None);
        }
        let spot = self.spots().into_iter().find(|spot| spot.place == place);
        spot.map(|spot| Some(spot.id)).ok_or(NoSuchPlace)
    }

    pub fn node_at(&self, place: &[usize]) -> Option<&Node> {
        self.node(self.at(place).ok()??)
    }

    /// The moves that lead to this one, with itself at the end.
    pub fn moves_to(&self, id: Option<usize>) -> Vec<Move> {
        let all = self.spots();
        let find = |id: usize| all.iter().find(|spot| spot.id == id);
        let Some(last) = id.and_then(find) else {
            return Vec::new();
        };
        let way = last.way.iter().filter_map(|&id| find(id)).chain([last]);
        way.map(|spot| spot.played).collect()
    }

    pub fn position_after(&self, id: Option<usize>) -> ChessPosition {
        let moves = self.moves_to(id).into_iter();
        moves.fold(self.start.clone(), |position, played| {
            after(&position, played)
        })
    }

    /// Looks for a move in a line and in all its variations.
    fn address(&self, id: usize) -> Option<Address> {
        fn search(line: &Line, id: usize) -> Option<Address> {
            line.iter().enumerate().find_map(|(index, node)| {
                if node.id == id {
                    let turns = Vec::new();
                    return Some(Address { turns, index });
                }
                let mut variations = node.variations.iter().enumerate();
                variations.find_map(|(slot, variation)| {
                    let mut address = search(variation, id)?;
                    address.turns.insert(0, (index, slot));
                    Some(address)
                })
            })
        }
        search(&self.moves, id)
    }

    pub fn node(&self, id: usize) -> Option<&Node> {
        let Address { turns, index } = self.address(id)?;
        self.line(&turns).get(index)
    }

    pub fn node_mut(&mut self, id: usize) -> Option<&mut Node> {
        let Address { turns, index } = self.address(id)?;
        self.line_mut(&turns).get_mut(index)
    }

    /// Where the next move after this one goes.
    fn next(&self, id: Option<usize>) -> Address {
        let last = id.and_then(|id| self.address(id));
        let index = last.as_ref().map_or(0, |last| last.index + 1);
        let turns = last.map_or_else(Vec::new, |last| last.turns);
        Address { turns, index }
    }

    /// The moves that the game has after this one, in reading order.
    pub fn replies(&self, id: Option<usize>) -> Vec<(usize, Move)> {
        let next = self.next(id);
        let all = alternatives(self.line(&next.turns), &next).into_iter();
        let nodes = all.map(|(address, line)| &line[address.index]);
        nodes.map(|node| (node.id, node.played)).collect()
    }

    /// The number after this move in its own line.
    pub fn following(&self, id: Option<usize>) -> Option<usize> {
        let Address { turns, index } = self.next(id);
        self.line(&turns).get(index).map(|node| node.id)
    }

    pub fn depth(&self) -> usize {
        self.spots().iter().map(Spot::depth).max().unwrap_or(0)
    }

    /// Plays a move after this one. Returns its number and whether the game did not have it.
    fn play(&mut self, id: Option<usize>, played: Move) -> Result<(usize, bool), PlayError> {
        if let Some((known, _)) = self.replies(id).iter().find(|(_, reply)| *reply == played) {
            return Ok((*known, false));
        }
        let new = Node {
            id: self.spots().iter().map(|spot| spot.id).max().unwrap_or(0) + 1,
            played,
            symbols: Vec::new(),
            // The comments of a game without moves now stand before its first move.
            before: mem::take(&mut self.comments),
            after: Vec::new(),
            variations: Vec::new(),
        };
        let number = new.id;
        let Address { turns, index } = self.next(id);
        let line = self.line_mut(&turns);
        match line.get_mut(index) {
            None => line.push(new),
            Some(_) if turns.len() == MAX_VARIATION_DEPTH => return Err(PlayError::TooDeep),
            Some(replaced) => replaced.variations.push(vec![new]),
        }
        Ok((number, true))
    }

    /// The comments that stand at a place: after a move, or at the start of the game.
    pub fn comments_at(&mut self, id: Option<usize>) -> &mut Vec<String> {
        match id {
            None if self.moves.is_empty() => &mut self.comments,
            None => &mut self.moves[0].before,
            Some(id) => match self.node_mut(id) {
                Some(node) => &mut node.after,
                None => unreachable!("the model lost the move {id}"),
            },
        }
    }

    /// The longest part of this line that the game has after a move, as the numbers of its moves.
    /// Of several that are as long, the first in reading order.
    fn longest_known(&self, id: Option<usize>, line: &[Move]) -> Vec<usize> {
        let mut longest = Vec::new();
        let Some((first, rest)) = line.split_first() else {
            return longest;
        };
        for (reply, played) in self.replies(id) {
            if played == *first {
                let way = [&[reply][..], &self.longest_known(Some(reply), rest)].concat();
                if way.len() > longest.len() {
                    longest = way;
                }
            }
        }
        longest
    }

    fn set_tag(&mut self, name: &str, value: &str, later: &[&str]) {
        let named = |names: &[&str]| {
            let mut tags = self.tags.iter();
            tags.position(|(name, _)| names.contains(&name.as_str()))
        };
        let last = (0..self.tags.len())
            .rev()
            .find(|&index| ROSTER.contains(&self.tags[index].0.as_str()));
        let index = match (named(&[name]), named(later), last) {
            (Some(copy), _, _) => copy,
            (None, Some(later), _) => later,
            (None, None, Some(last)) => last + 1,
            (None, None, None) => 0,
        };
        self.tags.retain(|(other, _)| other != name);
        self.tags.insert(index, (name.to_owned(), value.to_owned()));
    }
}

/// The move at this address of a line and all that can be played instead of it, in reading order
/// and each with its own line.
fn alternatives<'game>(line: &'game Line, address: &Address) -> Vec<(Address, &'game Line)> {
    let Some(node) = line.get(address.index) else {
        return Vec::new();
    };
    let mut all = vec![(address.clone(), line)];
    for (slot, variation) in node.variations.iter().enumerate() {
        let mut turns = address.turns.clone();
        turns.push((address.index, slot));
        all.extend(alternatives(variation, &Address { turns, index: 0 }));
    }
    all
}

fn collect_spots(
    line: &Line,
    next: &Address,
    place: &[usize],
    way: &[usize],
    spots: &mut Vec<Spot>,
) {
    for (choice, (mut address, line)) in alternatives(line, next).into_iter().enumerate() {
        let node = &line[address.index];
        let place = [place, &[choice]].concat();
        spots.push(Spot {
            id: node.id,
            played: node.played,
            place: place.clone(),
            way: way.to_vec(),
            address: address.clone(),
        });
        address.index += 1;
        collect_spots(line, &address, &place, &[way, &[node.id]].concat(), spots);
    }
}

pub fn after(position: &ChessPosition, played: Move) -> ChessPosition {
    match played {
        Move::Legal(chess_move) => {
            let mut next = position.clone();
            next.play(chess_move);
            next
        }
        Move::Null => match position.passed() {
            Some(next) => next,
            None => unreachable!("no game passes a turn in check"),
        },
    }
}

pub fn is_judgement(symbol: u8) -> bool {
    (1..=6).contains(&symbol)
}

pub fn is_assessment(symbol: u8) -> bool {
    [10, 13, 14, 15, 16, 17, 18, 19].contains(&symbol)
}

/// What one call of `mark_mistake` added.
#[derive(Clone, Debug)]
struct Marked {
    /// The main line up to the judged move.
    line: Vec<Move>,
    symbol: Option<u8>,
    better: Vec<Move>,
    known: usize,
    evaluation: Option<String>,
}

#[derive(Clone, Debug)]
pub struct State {
    pub game: Content,
    /// The number of the current move, or nothing at the start.
    pub current: Option<usize>,
    marked: Vec<Marked>,
    /// What the `FEN` tag said when the game was opened, if nobody can read it.
    refused_fen: Option<String>,
}

impl State {
    pub fn position(&self) -> ChessPosition {
        self.game.position_after(self.current)
    }

    pub fn place(&self) -> Vec<usize> {
        let spot = self.current.and_then(|id| self.game.spot(id));
        spot.map_or_else(Vec::new, |spot| spot.place)
    }

    /// Plays a move and goes to it. Returns its number and whether the game did not have it.
    fn play(&mut self, coordinates: Coordinates) -> Result<(usize, bool), PlayError> {
        let position = self.position();
        let played = coordinates.to_move(&position);
        let played = Move::Legal(played.ok_or(PlayError::IllegalMove)?);
        let (id, is_new) = self.game.play(self.current, played)?;
        self.current = Some(id);
        Ok((id, is_new))
    }

    /// Goes along a line to its end, in the copies of its moves that hold the longest part of it,
    /// and plays the moves that are missing.
    fn follow_line(&mut self, moves: &[Coordinates]) -> Result<(), PlayError> {
        let mut position = self.position();
        let mut line = Vec::new();
        for coordinates in moves {
            let played = coordinates.to_move(&position);
            let played = Move::Legal(played.ok_or(PlayError::IllegalMove)?);
            position = after(&position, played);
            line.push(played);
        }
        let known = self.game.longest_known(self.current, &line);
        self.current = known.last().copied().or(self.current);
        for &missing in &line[known.len()..] {
            self.current = Some(self.game.play(self.current, missing)?.0);
        }
        Ok(())
    }

    fn add_line(&mut self, from: Option<usize>, line: &Line) -> Result<(), AddNotesError> {
        let mut from = from;
        for note in line {
            if note.played == Move::Null {
                return Err(AddNotesError::NullMove);
            }
            let played = self.game.play(from, note.played);
            let (played, _) = played.map_err(|_| AddNotesError::TooDeep)?;
            let Some(node) = self.game.node_mut(played) else {
                unreachable!("the move was just played")
            };
            add_missing(&mut node.before, &note.before);
            add_missing(&mut node.after, &note.after);
            let judged = node.symbols.iter().any(|&symbol| is_judgement(symbol));
            let assessed = node.symbols.iter().any(|&symbol| is_assessment(symbol));
            for &symbol in &note.symbols {
                if node.symbols.contains(&symbol)
                    || judged && is_judgement(symbol)
                    || assessed && is_assessment(symbol)
                {
                    continue;
                }
                node.symbols.push(symbol);
                if is_judgement(symbol) {
                    node.symbols.sort_by_key(|&symbol| !is_judgement(symbol));
                }
            }
            for variation in &note.variations {
                self.add_line(from, variation)?;
            }
            from = Some(played);
        }
        Ok(())
    }

    /// A `FEN` tag that nobody can read stays as long as the game has only tags. No reader could
    /// read a move or a comment behind it, so it names the start then.
    fn name_start(&mut self) {
        let has_only_tags = self.game.moves.is_empty() && self.game.comments.is_empty();
        let mut tags = self.game.tags.iter_mut();
        if let Some(refused) = &self.refused_fen
            && let Some((_, fen)) = tags.find(|(name, _)| name == "FEN")
        {
            *fen = if has_only_tags {
                refused.clone()
            } else {
                self.game.start.fen()
            };
        }
    }

    /// Goes to the last of these moves that the game still has.
    fn stay_on(&mut self, way: &[usize]) {
        let kept = way.iter().rev().find(|id| self.game.node(**id).is_some());
        self.current = kept.copied();
    }

    /// The way to the current move, with itself at the end.
    fn way(&self) -> Vec<usize> {
        let spot = self.current.and_then(|id| self.game.spot(id));
        spot.map_or_else(Vec::new, |spot| [&spot.way[..], &[spot.id]].concat())
    }

    fn remove_variation(&mut self, turns: &[(usize, usize)]) {
        let way = self.way();
        if let Some((&(index, slot), outer)) = turns.split_last() {
            self.game.line_mut(outer)[index].variations.remove(slot);
        }
        self.stay_on(&way);
    }

    /// The moves of a better line that are still there.
    fn better_line(&self, marked: &Marked) -> Vec<usize> {
        let before = marked.line.len().checked_sub(2);
        let before = before.and_then(|ply| self.game.moves.get(ply));
        let before = before.map(|node| node.id);
        let mut line = Vec::new();
        for &played in &marked.better {
            let replies = self.game.replies(line.last().copied().or(before));
            match replies.iter().find(|(_, reply)| *reply == played) {
                Some((reply, _)) => line.push(*reply),
                None => break,
            }
        }
        line
    }

    /// The moves that `mark_mistake` added.
    pub fn suggested(&self) -> Vec<usize> {
        let lines = self.marked.iter();
        let lines =
            lines.flat_map(|marked| self.better_line(marked).into_iter().skip(marked.known));
        lines.collect()
    }

    /// Adds to `stays` why something had to stay, if there is a single reason for it.
    fn take_back(&mut self, marked: &Marked, stays: &mut Vec<&'static str>) {
        let main: Vec<Move> = self.game.moves.iter().map(|node| node.played).collect();
        let ply = marked.line.len() - 1;
        if !main.starts_with(&marked.line) {
            return;
        }
        let symbols = &mut self.game.moves[ply].symbols;
        symbols.retain(|&symbol| Some(symbol) != marked.symbol);
        if marked.symbol.is_some() && symbols.iter().any(|&symbol| is_judgement(symbol)) {
            stays.push("another-symbol");
        }
        let mut line = self.better_line(marked);
        while line.len() > marked.known {
            let Some(address) = line.last().and_then(|id| self.game.address(*id)) else {
                return;
            };
            let Address { turns, index } = address;
            let own = self.game.line(&turns);
            let node = &own[index];
            let expected: Vec<String> = match &marked.evaluation {
                Some(value) if line.len() == 1 => vec![format!("[%eval {value}]")],
                _ => Vec::new(),
            };
            let reasons = [
                ("symbol", !node.symbols.is_empty()),
                ("comment-before", !node.before.is_empty()),
                ("comment", node.after != expected),
                ("variation", !node.variations.is_empty()),
                ("continued", index + 1 < own.len()),
            ];
            let mut reasons = reasons.iter().filter(|(_, is_one)| *is_one);
            if let Some((reason, _)) = reasons.next() {
                if reasons.next().is_none() {
                    stays.push(reason);
                }
                return;
            }
            if index == 0 && !turns.is_empty() {
                self.remove_variation(&turns);
            } else {
                let way = self.way();
                self.game.line_mut(&turns).pop();
                self.stay_on(&way);
            }
            line.pop();
        }
    }
}

/// A comment without text has a place before a move only at the start of a line or behind a
/// variation.
fn drop_comments_without_place(line: &mut Line) {
    for index in 0..line.len() {
        if index > 0 && line[index - 1].variations.is_empty() {
            line[index].before.retain(|comment| !comment.is_empty());
        }
        for variation in &mut line[index].variations {
            drop_comments_without_place(variation);
        }
    }
}

fn add_missing(comments: &mut Vec<String>, others: &[String]) {
    for comment in others {
        if !comment.is_empty() && !comments.contains(comment) {
            comments.push(comment.clone());
        }
    }
}

/// The editor: the current state and the whole game before and after every change.
pub struct Model {
    pub now: State,
    pub revision: usize,
    pub earlier: Vec<State>,
    pub undone: Vec<State>,
}

impl Model {
    pub fn new(game: Content, revision: usize) -> Self {
        let fen = game.tags.iter().find(|(name, _)| name == "FEN");
        let refused_fen = fen.map(|(_, fen)| fen.clone());
        Self {
            now: State {
                refused_fen: refused_fen.filter(|fen| fen.parse::<WrittenPosition>().is_err()),
                game,
                current: None,
                marked: Vec::new(),
            },
            revision,
            earlier: Vec::new(),
            undone: Vec::new(),
        }
    }

    /// Makes an edit. Nothing stays of a refused one, and one that leaves the game as it is only
    /// moves the place. Returns whether the game is another one now.
    pub fn edit<E>(&mut self, edit: impl FnOnce(&mut State) -> Result<(), E>) -> Result<bool, E> {
        let mut next = self.now.clone();
        edit(&mut next)?;
        drop_comments_without_place(&mut next.game.moves);
        if next.game != self.now.game {
            next.name_start();
        }
        let before = mem::replace(&mut self.now, next);
        if self.now.game == before.game {
            return Ok(false);
        }
        self.revision += 1;
        self.earlier.push(before);
        self.undone.clear();
        Ok(true)
    }

    pub fn undo(&mut self) -> bool {
        let Some(earlier) = self.earlier.pop() else {
            return false;
        };
        self.undone.push(mem::replace(&mut self.now, earlier));
        self.revision += 1;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(undone) = self.undone.pop() else {
            return false;
        };
        self.earlier.push(mem::replace(&mut self.now, undone));
        self.revision += 1;
        true
    }

    pub fn forget_last_change(&mut self) -> bool {
        let Some(earlier) = self.earlier.pop() else {
            return false;
        };
        self.now = earlier;
        self.undone.clear();
        self.revision -= 1;
        true
    }

    pub fn back(&mut self) -> bool {
        let way = self.now.way();
        self.now.current = way.len().checked_sub(2).map(|index| way[index]);
        !way.is_empty()
    }

    pub fn forward(&mut self) -> bool {
        let next = self.now.game.following(self.now.current);
        self.now.current = next.or(self.now.current);
        next.is_some()
    }

    pub fn go_to(&mut self, place: &[usize]) -> Result<(), NoSuchPlace> {
        self.now.current = self.now.game.at(place)?;
        Ok(())
    }

    pub fn play(&mut self, coordinates: Coordinates) -> Result<(), PlayError> {
        self.edit(|state| state.play(coordinates).map(|_| ()))
            .map(|_| ())
    }

    pub fn add_variation(&mut self, moves: &[Coordinates]) -> Result<bool, PlayError> {
        self.edit(|state| {
            let current = state.current;
            state.follow_line(moves)?;
            state.current = current;
            Ok(())
        })
    }

    pub fn follow_line(&mut self, moves: &[Coordinates]) -> Result<bool, PlayError> {
        self.edit(|state| state.follow_line(moves))
    }

    pub fn insert_game(
        &mut self,
        inserted: &Content,
        citation: &str,
    ) -> Result<Option<Vec<usize>>, InsertGameError> {
        let mut origin = None;
        let changed = self.edit(|state| {
            let mut position = inserted.start.clone();
            let mut reached = None;
            for (index, node) in inserted.moves.iter().enumerate() {
                if reached.is_none() && position == state.position() {
                    reached = Some(index);
                }
                position = after(&position, node.played);
            }
            if reached.is_none() && inserted.start != state.game.start {
                return Err(InsertGameError::NeverMeets);
            }
            let line = &inserted.moves[reached.unwrap_or(0)..];
            let line: Vec<_> = line.iter().map(|node| node.played).collect();
            if line.contains(&Move::Null) {
                return Err(InsertGameError::NullMove);
            }
            let from = reached.and(state.current);
            let known = state.game.longest_known(from, &line);
            let mut last = known.last().copied().or(from);
            if known.len() < line.len() {
                let before = last.and_then(|last| state.game.spot(last));
                origin = Some(before.map_or_else(Vec::new, |spot| spot.place));
            }
            for &missing in &line[known.len()..] {
                let played = state.game.play(last, missing);
                last = Some(played.map_err(|_| InsertGameError::TooDeep)?.0);
            }
            if origin.is_some() && !citation.is_empty() {
                state.game.comments_at(last).push(citation.to_owned());
            }
            Ok(())
        })?;
        assert_eq!(changed, origin.is_some());
        Ok(origin)
    }

    pub fn add_notes(&mut self, notes: &Content) -> Result<bool, AddNotesError> {
        self.edit(|state| {
            if notes.start != state.game.start {
                return Err(AddNotesError::AnotherStart);
            }
            state.add_line(None, &notes.moves)?;
            add_missing(state.game.comments_at(None), &notes.comments);
            Ok(())
        })
    }

    pub fn cite(&mut self, citation: &str) -> bool {
        let changed = self.edit(|state| {
            let comments = state.game.comments_at(state.current);
            add_missing(comments, &[citation.to_owned()]);
            Ok::<_, NoSuchPlace>(())
        });
        changed == Ok(true)
    }

    pub fn set_start(&mut self, position: &ChessPosition) -> Result<bool, TagError> {
        self.edit(|state| {
            let game = &mut state.game;
            game.tags
                .retain(|(name, _)| name != "SetUp" && name != "FEN");
            if game.tags.iter().any(|(name, _)| name == "Result") {
                game.set_tag("Result", "*", &[]);
            }
            refuse_repeated_first_tag(&game.tags)?;
            if position.written() != WrittenPosition::start() {
                for (name, value) in [("SetUp", "1".to_owned()), ("FEN", position.fen())] {
                    game.tags.push((name.to_owned(), value));
                }
            }
            game.start = position.clone();
            game.comments.clear();
            game.moves.clear();
            game.result = Outcome::Unknown;
            state.current = None;
            state.marked.clear();
            state.refused_fen = None;
            Ok(())
        })
    }

    pub fn set_comment(&mut self, text: &str) -> Result<bool, AnnotationError> {
        if !is_writable(text.trim()) {
            return Err(AnnotationError::InvalidComment);
        }
        self.edit(|state| {
            let comments = state.game.comments_at(state.current);
            let earlier = comments::without(comments, Kind::is_shape);
            let mut all = comments.clone();
            all.push(text.trim().to_owned());
            let parts = [
                vec![comments::without(&all[all.len() - 1..], Kind::is_shape)],
                comments::hidden(&[earlier], |_| true),
                comments::shape_commands(&comments::shapes(&all)),
            ];
            *comments = comments::joined(&parts.concat());
            refuse_unwritable(comments)
        })
    }

    pub fn set_shapes(&mut self, shapes: &[String]) -> Result<bool, AnnotationError> {
        self.edit(|state| {
            let comments = state.game.comments_at(state.current);
            let text = comments::without(comments, Kind::is_shape);
            let parts = [vec![text], comments::shape_commands(shapes)];
            *comments = comments::joined(&parts.concat());
            refuse_unwritable(comments)
        })
    }

    pub fn edit_move_comment(
        &mut self,
        place: &[usize],
        text: &str,
        before: bool,
        number: Option<usize>,
    ) -> Result<bool, AnnotationError> {
        let text = text.trim().to_owned();
        let is_plain = comments::hidden(slice::from_ref(&text), |_| true).is_empty();
        if !is_writable(&text) || !is_plain {
            return Err(AnnotationError::InvalidComment);
        }
        self.edit(|state| {
            let at_start = place.is_empty() && before && number.is_some();
            let comments = if at_start && state.game.moves.is_empty() {
                &mut state.game.comments
            } else {
                let node = find(&mut state.game, place)?;
                if before {
                    &mut node.before
                } else {
                    &mut node.after
                }
            };
            let is_visible = |comment: &String| {
                !comments::without(slice::from_ref(comment), |_| true).is_empty()
            };
            let visible: Vec<usize> = (0..comments.len())
                .filter(|&slot| is_visible(&comments[slot]))
                .collect();
            let (first, count) = match number {
                None => (0, comments.len()),
                Some(number) if number < visible.len() => (visible[number], 1),
                Some(0) => (comments.len(), 0),
                Some(_) => return Err(AnnotationError::InvalidComment),
            };
            let replaced: Vec<String> = comments.drain(first..first + count).collect();
            let parts = [vec![text], comments::hidden(&replaced, |_| true)].concat();
            for comment in comments::joined(&parts) {
                comments.insert(first, comment);
            }
            refuse_unwritable(comments)
        })
    }

    /// Takes the times as PGN writes them. A time that nobody can read is absent.
    pub fn set_times(
        &mut self,
        place: &[usize],
        times: [Option<&str>; 2],
    ) -> Result<bool, AnnotationError> {
        self.edit(|state| {
            let node = find(&mut state.game, place)?;
            for (kind, time) in [Kind::Clock, Kind::Elapsed].into_iter().zip(times) {
                match time.ok_or(AnnotationError::InvalidComment)? {
                    "" => comments::remove(&mut node.after, &kind),
                    time => comments::replace_first(&mut node.after, &kind, time),
                }
            }
            Ok(())
        })
    }

    pub fn mark_novelty(&mut self, ply: usize, comment: &str) -> Result<bool, AnnotationError> {
        let comment = comment.trim().to_owned();
        if !is_writable(&comment) {
            return Err(AnnotationError::InvalidComment);
        }
        self.edit(|state| {
            let node = state.game.moves.get_mut(ply);
            let node = node.ok_or(AnnotationError::NoMove)?;
            if !node.symbols.contains(&146) {
                node.symbols.push(146);
            }
            add_missing(&mut node.after, &[comment]);
            Ok(())
        })
    }

    pub fn mark_mistake(
        &mut self,
        ply: usize,
        symbol: u8,
        better: &[Coordinates],
        evaluation: Option<&str>,
    ) -> Result<bool, PlayError> {
        self.edit(|state| {
            let current = state.current;
            let before = ply.checked_sub(1).and_then(|ply| state.game.moves.get(ply));
            state.current = before.map(|node| node.id);
            let line = state.game.moves.iter().take(ply + 1);
            let line: Vec<Move> = line.map(|node| node.played).collect();
            let node = state.game.moves.get_mut(ply);
            let node = node.ok_or(PlayError::IllegalMove)?;
            let is_new = !node.symbols.iter().any(|&symbol| is_judgement(symbol));
            if is_new {
                node.symbols.insert(0, symbol);
            }
            let mut marked = Marked {
                line,
                symbol: is_new.then_some(symbol),
                better: Vec::new(),
                known: 0,
                evaluation: evaluation.map(str::to_owned),
            };
            for &coordinates in better {
                let (id, is_new) = state.play(coordinates)?;
                marked.known += usize::from(!is_new);
                let Some(node) = state.game.node_mut(id) else {
                    unreachable!("a move was just played")
                };
                marked.better.push(node.played);
                if let (1, Some(value)) = (marked.better.len(), evaluation) {
                    comments::replace_first(&mut node.after, &Kind::Evaluation, value);
                }
            }
            state.marked.push(marked);
            state.current = current;
            Ok(())
        })
    }

    /// Also returns the reasons why something had to stay.
    pub fn take_back_mistakes(&mut self) -> (bool, Vec<&'static str>) {
        let mut stays = Vec::new();
        let changed = self.edit(|state| {
            for marked in mem::take(&mut state.marked) {
                state.take_back(&marked, &mut stays);
            }
            Ok::<_, NoSuchPlace>(())
        });
        (changed == Ok(true), stays)
    }

    pub fn record_evaluations(&mut self, values: &[Option<&str>]) -> bool {
        let changed = self.edit(|state| {
            for (node, value) in state.game.moves.iter_mut().zip(values) {
                if let Some(value) = value {
                    comments::replace_first(&mut node.after, &Kind::Evaluation, value);
                }
            }
            Ok::<_, NoSuchPlace>(())
        });
        changed == Ok(true)
    }

    pub fn set_tag(&mut self, order: usize, text: &str) -> Result<bool, TagError> {
        let (name, text) = (ROSTER[order], text.trim());
        if text.contains(['\n', '\r']) {
            return Err(TagError::LineBreak);
        }
        if name == "Date" && !text.is_empty() && !is_date(text) {
            return Err(TagError::InvalidDate);
        }
        if text.contains("\u{feff}[") {
            return Err(TagError::UnwritableValue);
        }
        self.edit(|state| {
            let tags = &mut state.game.tags;
            if !text.is_empty() {
                state.game.set_tag(name, text, &ROSTER[order + 1..]);
                return Ok(());
            }
            let was_first = tags.first().is_some_and(|(first, _)| first == name);
            tags.retain(|(other, _)| other != name);
            if was_first {
                refuse_repeated_first_tag(tags)?;
            }
            Ok(())
        })
    }

    pub fn set_result(&mut self, result: Outcome, text: &str) -> bool {
        let changed = self.edit(|state| {
            state.game.set_tag("Result", text, &[]);
            state.game.result = result;
            Ok::<_, NoSuchPlace>(())
        });
        changed == Ok(true)
    }

    pub fn set_judgement(
        &mut self,
        place: &[usize],
        symbol: Option<u8>,
    ) -> Result<bool, AnnotationError> {
        self.edit(|state| {
            let symbols = &mut find(&mut state.game, place)?.symbols;
            symbols.retain(|&other| !is_judgement(other));
            *symbols = symbol.into_iter().chain(symbols.iter().copied()).collect();
            Ok(())
        })
    }

    pub fn set_assessment(
        &mut self,
        place: &[usize],
        symbol: Option<u8>,
    ) -> Result<bool, AnnotationError> {
        self.edit(|state| {
            let symbols = &mut find(&mut state.game, place)?.symbols;
            symbols.retain(|&other| !is_assessment(other));
            let mut behind = symbols.len();
            while behind > 0 && !is_judgement(symbols[behind - 1]) {
                behind -= 1;
            }
            let rest = symbols.split_off(behind);
            symbols.extend(symbol);
            symbols.extend(rest);
            Ok(())
        })
    }

    pub fn promote(&mut self, place: &[usize]) -> Result<bool, EditVariationError> {
        self.edit(|state| {
            let turns = variation(&state.game, place)?;
            let Some((&(index, slot), outer)) = turns.split_last() else {
                return Err(EditVariationError::NoVariation);
            };
            let line = state.game.line_mut(outer);
            // The line is cut before the replaced move, and both halves change places.
            let mut old = line.split_off(index);
            let mut others = mem::take(&mut old[0].variations);
            let mut new = others.remove(slot);
            let own = mem::take(&mut new[0].variations);
            let behind = others.split_off(slot);
            new[0].variations = [others, vec![old], own, behind].concat();
            line.extend(new);
            if state.game.depth() > MAX_VARIATION_DEPTH {
                return Err(EditVariationError::TooDeep);
            }
            Ok(())
        })
    }

    pub fn delete_variation(&mut self, place: &[usize]) -> Result<bool, EditVariationError> {
        self.edit(|state| {
            let turns = variation(&state.game, place)?;
            state.remove_variation(&turns);
            Ok(())
        })
    }

    pub fn delete_rest(&mut self, place: &[usize]) -> Result<bool, NoSuchPlace> {
        self.edit(|state| {
            let way = state.way();
            match state.game.at(place)? {
                None => state.game.moves.clear(),
                Some(id) => {
                    let Address { turns, index } = state.game.next(Some(id));
                    state.game.line_mut(&turns).truncate(index);
                }
            }
            state.stay_on(&way);
            Ok(())
        })
    }

    /// The text and the shapes that a player sees at the current place.
    pub fn comment(&mut self) -> (String, Vec<String>) {
        let comments = self.now.game.comments_at(self.now.current).clone();
        let text = comments::without(&comments, Kind::is_shape);
        let text = comments::without(&[text], |_| true);
        (text, comments::shapes(&comments))
    }

    pub fn branch_off(&self, tags: &[(String, String)]) -> Content {
        let of_start =
            |(name, _): &&(String, String)| ["Variant", "SetUp", "FEN"].contains(&name.as_str());
        let game = &self.now.game;
        let moves = game.moves_to(self.now.current).into_iter();
        Content {
            tags: [
                tags,
                &game
                    .tags
                    .iter()
                    .filter(of_start)
                    .cloned()
                    .collect::<Vec<_>>(),
            ]
            .concat(),
            start: game.start.clone(),
            comments: Vec::new(),
            moves: moves.map(bare).collect(),
            result: Outcome::Unknown,
        }
    }
}

/// Whether PGN can hold the comment. No other text of these tests has a byte order mark.
fn is_writable(comment: &str) -> bool {
    !comment.contains(['}', '\u{feff}']) && comment.len() <= LIMIT
}

fn refuse_unwritable(comments: &[String]) -> Result<(), AnnotationError> {
    let all = comments.iter().all(|comment| is_writable(comment));
    all.then_some(()).ok_or(AnnotationError::InvalidComment)
}

fn bare(played: Move) -> Node {
    Node {
        id: 0,
        played,
        symbols: Vec::new(),
        before: Vec::new(),
        after: Vec::new(),
        variations: Vec::new(),
    }
}

fn find<'a>(game: &'a mut Content, place: &[usize]) -> Result<&'a mut Node, AnnotationError> {
    let id = game.at(place).ok().flatten();
    id.and_then(|id| game.node_mut(id))
        .ok_or(AnnotationError::NoMove)
}

/// The way into the innermost variation around a place.
fn variation(game: &Content, place: &[usize]) -> Result<Vec<(usize, usize)>, EditVariationError> {
    let spot = game.at(place).ok().flatten().and_then(|id| game.spot(id));
    spot.map(|spot| spot.address.turns)
        .filter(|turns| !turns.is_empty())
        .ok_or(EditVariationError::NoVariation)
}

fn refuse_repeated_first_tag(tags: &[(String, String)]) -> Result<(), TagError> {
    match tags.split_first() {
        Some(((first, _), rest)) if rest.iter().any(|(name, _)| name == first) => {
            Err(TagError::RepeatedFirstTag)
        }
        _ => Ok(()),
    }
}

/// A date such as `1999.12.31`, in which any part can be unknown.
fn is_date(text: &str) -> bool {
    let pad = |number: usize| format!("{number:02}");
    let [year, month, day] = text.split('.').collect::<Vec<_>>()[..] else {
        return false;
    };
    let is_digit = |letter: char| "0123456789".contains(letter);
    (year == "????" || year.chars().count() == 4 && year.chars().all(is_digit))
        && (month == "??" || (1..=12).map(pad).any(|number| number == month))
        && (day == "??" || (1..=31).map(pad).any(|number| number == day))
}

/// The evaluations of the tests and how a comment writes them.
pub const EVALUATIONS: [(Evaluation, &str); 7] = [
    (Evaluation::Centipawns(0), "0.00"),
    (Evaluation::Centipawns(-5), "-0.05"),
    (Evaluation::Centipawns(123), "1.23"),
    (Evaluation::Centipawns(-1040), "-10.40"),
    (Evaluation::Centipawns(i32::MIN), "-21474836.48"),
    (Evaluation::Mate(3), "#3"),
    (Evaluation::Mate(-12), "#-12"),
];
