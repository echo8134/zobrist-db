//! The edits of the story, with everything that they can choose.

use std::{mem, slice};

use zobrist_core::editor::{EditableTag, GameEditor, MoveSymbol, Place, PlayError, PositionSymbol};
use zobrist_core::game::{AnnotationSymbol, Game, Outcome};
use zobrist_core::pgn::write_game;
use zobrist_core::rules::{CastlingRules, Coordinates, WrittenPosition};
use zobrist_core::shapes::split;

use crate::comments::{LIMIT, without};
use crate::model::{Content, EVALUATIONS, Model, Node, ROSTER};
use crate::random::Random;
use crate::session::{Session, same, shape_names, shortened};
use crate::{Kind, SOURCES, Step, game};

const COMMENTS: [&str; 20] = [
    "",
    "good",
    " Two  words\t",
    "é, ŝ, 棋 and 🙂",
    "[%clk 1:02:03] time",
    "a [%csl Ge4,Re4] b [%cal Ya1h8,Ra1h8,Ya1h8]",
    "[%cal Ge2e4][%csl Ge4]",
    "[%emt 0:00:59.5] [%eval 0.50,20]",
    "[%clk 9:99:99] [%csl Ge9] [%cal Ge4e4] [%csl éa1]",
    "[%clk 1:02:03",
    "[%zobrist before] quoted",
    "[%zobrist literal] quoted",
    "first\nsecond",
    "(1. e4) ; $3 \\ \"",
    "{ open",
    "closed }",
    "\u{feff}[Event \"x\"]",
    "[%clk 0:05:07] [%eval 1] x [%clk 1:02:03] [%eval #3]",
    "[ %clk 1:02:03] ]",
    "[%unknown 3] [%csl]",
];

/// How a comment of the longest kind begins. Some of these starts are marks or commands.
const STARTS_OF_LONG_COMMENTS: [&str; 6] = [
    "",
    "",
    "[%zobrist before] ",
    "[%zobrist literal] ",
    "[%eval 0.50,20] ",
    "[%clk 1:02:03] [%csl Ge4] ",
];

/// What a player types as a time, and how PGN writes it. An empty time takes it away.
const TIMES: [(&str, Option<&str>); 10] = [
    ("", Some("")),
    (" ", Some("")),
    (" 1:02:03 ", Some("1:02:03")),
    ("90:00", Some("1:30:00")),
    ("5:07", Some("0:05:07")),
    ("0:00:59.5", Some("0:00:59.5")),
    ("600:00", Some("10:00:00")),
    ("1:60:00", None),
    ("é:00", None),
    ("12", None),
];

const TAG_VALUES: [&str; 8] = [
    "",
    " \t",
    " Zoë \"Z\" \\ ",
    "棋 🙂",
    "a\nb",
    "a\rb",
    "\u{feff}[x",
    "A",
];

const DATES: [&str; 12] = [
    "",
    "2024.02.31",
    "????.??.??",
    "1999.??.01",
    "0000.01.10",
    "1999.13.01",
    "1999.00.01",
    "1999.12.32",
    "199é.1.1",
    "1999.12",
    "1999.12.31.1",
    "1999-12-31",
];

const TAGS: [EditableTag; 6] = [
    EditableTag::Event,
    EditableTag::Site,
    EditableTag::Date,
    EditableTag::Round,
    EditableTag::White,
    EditableTag::Black,
];

const RESULTS: [(Outcome, &str); 4] = [
    (Outcome::WhiteWin, "1-0"),
    (Outcome::BlackWin, "0-1"),
    (Outcome::Draw, "1/2-1/2"),
    (Outcome::Unknown, "*"),
];

const STARTS: [&str; 3] = [
    "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1",
    "4k3/P6p/8/8/8/8/p6P/R3K2R b KQ - 3 37",
    "8/8/8/8/8/5k2/5p2/5K2 w - - 0 1",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    Play,
    AddVariation,
    FollowLine,
    InsertGame,
    AddNotes,
    CiteGame,
    SetStart,
    SetComment,
    SetShapes,
    SetCommentAt,
    SetCommentBefore,
    ChangeOneComment,
    SetTimes,
    MarkNovelty,
    MarkMistake,
    TakeBackMistakes,
    RecordEvaluations,
    SetTag,
    SetResult,
    SetMoveSymbol,
    SetPositionSymbol,
    Promote,
    DeleteVariation,
    DeleteRest,
    InOneStep,
    Undo,
    Redo,
    Forget,
    Back,
    Forward,
    GoTo,
    Reopen,
}

/// How often each edit comes up, and everything that has to happen to it in a whole run.
pub const EDITS: [(Edit, usize, &str); 32] = [
    (Edit::Play, 14, "changed kept IllegalMove TooDeep"),
    (Edit::AddVariation, 6, "changed kept IllegalMove TooDeep"),
    (Edit::FollowLine, 6, "changed kept IllegalMove TooDeep"),
    (
        Edit::InsertGame,
        5,
        "changed kept NeverMeets NullMove TooDeep",
    ),
    (
        Edit::AddNotes,
        4,
        "changed kept AnotherStart NullMove TooDeep",
    ),
    (Edit::CiteGame, 2, "changed kept"),
    (Edit::SetStart, 1, "changed kept RepeatedFirstTag"),
    (Edit::SetComment, 6, "changed kept InvalidComment"),
    (Edit::SetShapes, 3, "changed kept"),
    (Edit::SetCommentAt, 3, "changed kept InvalidComment NoMove"),
    (
        Edit::SetCommentBefore,
        3,
        "changed kept InvalidComment NoMove",
    ),
    (
        Edit::ChangeOneComment,
        7,
        "changed kept InvalidComment NoMove behind-hidden",
    ),
    (
        Edit::SetTimes,
        6,
        "changed kept InvalidComment NoMove clears-several clears-beside-empty",
    ),
    (Edit::MarkNovelty, 3, "changed kept InvalidComment NoMove"),
    (Edit::MarkMistake, 7, "changed kept IllegalMove"),
    (
        Edit::TakeBackMistakes,
        4,
        "changed kept another-symbol symbol comment-before comment variation continued",
    ),
    (Edit::RecordEvaluations, 2, "changed kept"),
    (
        Edit::SetTag,
        5,
        "changed kept LineBreak InvalidDate UnwritableValue RepeatedFirstTag",
    ),
    (Edit::SetResult, 2, "changed kept"),
    (Edit::SetMoveSymbol, 4, "changed kept NoMove"),
    (Edit::SetPositionSymbol, 4, "changed kept NoMove"),
    (
        Edit::Promote,
        6,
        "changed NoVariation TooDeep shifted shifted-far",
    ),
    (
        Edit::DeleteVariation,
        7,
        "changed NoVariation shifted shifted-far",
    ),
    (Edit::DeleteRest, 2, "changed kept NoSuchPlace"),
    (Edit::InOneStep, 4, "changed kept refused taken-back"),
    (Edit::Undo, 7, "changed false"),
    (Edit::Redo, 5, "changed false"),
    (Edit::Forget, 2, "changed false"),
    (Edit::Back, 4, "kept false"),
    (Edit::Forward, 4, "kept false"),
    (Edit::GoTo, 12, "kept NoSuchPlace"),
    (Edit::Reopen, 1, "kept"),
];

/// The edits that write comments, or that change what stands around one.
pub const EDITS_OF_A_LONG_GAME: [Edit; 20] = [
    Edit::Play,
    Edit::AddNotes,
    Edit::SetComment,
    Edit::SetComment,
    Edit::SetShapes,
    Edit::SetCommentAt,
    Edit::SetCommentBefore,
    Edit::SetCommentBefore,
    Edit::ChangeOneComment,
    Edit::SetTimes,
    Edit::MarkNovelty,
    Edit::MarkMistake,
    Edit::TakeBackMistakes,
    Edit::RecordEvaluations,
    Edit::RecordEvaluations,
    Edit::Promote,
    Edit::DeleteVariation,
    Edit::DeleteVariation,
    Edit::Undo,
    Edit::GoTo,
];

impl Edit {
    /// Whether the edit is a step in the history or the game, which answers whether there was one.
    pub fn is_navigation(self) -> bool {
        let steps = [
            Edit::Undo,
            Edit::Redo,
            Edit::Forget,
            Edit::Back,
            Edit::Forward,
        ];
        steps.contains(&self)
    }
}

/// Whether a comment without text stands in front of the shown one with this number.
fn is_behind_hidden(node: &Node, is_before: bool, number: usize) -> bool {
    let comments = if is_before { &node.before } else { &node.after };
    let is_shown = |comment: &String| !without(slice::from_ref(comment), |_| true).is_empty();
    let mut shown = (0..comments.len()).filter(|&slot| is_shown(&comments[slot]));
    shown.nth(number).is_some_and(|slot| slot != number)
}

/// What the editor and the model answered.
type Answers = [String; 2];

fn answers(editor: &impl std::fmt::Debug, model: &impl std::fmt::Debug) -> Answers {
    [format!("{editor:?}"), format!("{model:?}")]
}

fn names(line: &[Coordinates]) -> String {
    let names: Vec<String> = line.iter().map(ToString::to_string).collect();
    names.join(" ")
}

fn written(game: &Game) -> String {
    let mut pgn = Vec::new();
    match write_game(game, &mut pgn) {
        Ok(()) => shortened(&String::from_utf8(pgn).unwrap()),
        Err(_) => shortened(&format!("{game:?}")),
    }
}

/// A text with this start and as many bytes, most of them in letters like this one.
pub fn long_text(start: &str, letter: &str, length: usize) -> String {
    let room = length - start.len();
    let fill = "x".repeat(room % letter.len());
    format!("{start}{fill}{}", letter.repeat(room / letter.len()))
}

impl Session {
    /// Makes one edit on both sides and returns their answers.
    pub fn make(&mut self, edit: Edit, random: &mut Random) -> Result<Answers, String> {
        Ok(match edit {
            Edit::Play => self.play(random),
            Edit::AddVariation | Edit::FollowLine => self.add_line(edit, random),
            Edit::InsertGame | Edit::AddNotes | Edit::CiteGame => self.use_game(edit, random),
            Edit::SetStart => self.set_start(random),
            Edit::SetComment | Edit::SetShapes => self.comment_here(edit, random),
            Edit::SetCommentAt | Edit::SetCommentBefore | Edit::ChangeOneComment => {
                self.comment_at(edit, random)
            }
            Edit::SetTimes => self.set_times(random),
            Edit::MarkNovelty => self.mark_novelty(random),
            Edit::MarkMistake => self.mark_mistake(random),
            Edit::TakeBackMistakes | Edit::RecordEvaluations | Edit::SetResult => {
                self.change_silently(edit, random)
            }
            Edit::SetTag => self.set_tag(random),
            Edit::SetMoveSymbol | Edit::SetPositionSymbol => self.set_symbol(edit, random),
            Edit::Promote | Edit::DeleteVariation | Edit::DeleteRest => {
                self.change_lines(edit, random)
            }
            Edit::InOneStep => self.make_in_one_step(random)?,
            Edit::Undo | Edit::Redo | Edit::Forget | Edit::Back | Edit::Forward => self.step(edit),
            Edit::GoTo => {
                let place = self.choose_place(random);
                self.story.push(format!("go to {place:?}"));
                let editor = self.editor.go_to(Place(place.clone()));
                answers(&editor, &self.model.go_to(&place))
            }
            Edit::Reopen => self.reopen(),
        })
    }

    /// The text of a comment. In a long game it is often as long as a comment may be, a little
    /// shorter or one byte longer.
    fn choose_text(&self, random: &mut Random) -> String {
        if !self.is_long || random.below(3) == 0 {
            return COMMENTS[random.below(20)].to_owned();
        }
        let start = STARTS_OF_LONG_COMMENTS[random.below(6)];
        let letter = ["x", "é", "棋", "🙂"][random.below(4)];
        let length = [LIMIT, LIMIT, LIMIT - 1, LIMIT - 12, LIMIT + 1][random.below(5)];
        long_text(start, letter, length)
    }

    fn step(&mut self, edit: Edit) -> Answers {
        self.story.push(format!("{edit:?}"));
        let (editor, model) = (&mut self.editor, &mut self.model);
        let answer = if edit == Edit::Undo {
            [editor.undo(), model.undo()]
        } else if edit == Edit::Redo {
            [editor.redo(), model.redo()]
        } else if edit == Edit::Forget {
            [editor.forget_last_change(), model.forget_last_change()]
        } else if edit == Edit::Back {
            [editor.back(), model.back()]
        } else {
            [editor.forward(), model.forward()]
        };
        answer.map(|answer| answer.to_string())
    }

    fn play(&mut self, random: &mut Random) -> Answers {
        let line = self.choose_line(self.model.now.current, random);
        let chosen = line.first().copied();
        let chosen = chosen.unwrap_or_else(|| {
            let position = self.model.now.position();
            Self::choose_move(&position, random)
        });
        self.story.push(format!("play {chosen}"));
        let editor = match chosen {
            Coordinates::Move {
                from,
                to,
                promotion,
            } => self.editor.play(from, to, promotion),
            Coordinates::Pass => Err(PlayError::IllegalMove),
        };
        answers(&editor, &self.model.play(chosen))
    }

    fn add_line(&mut self, edit: Edit, random: &mut Random) -> Answers {
        let line = self.choose_line(self.model.now.current, random);
        self.story.push(format!("{edit:?} {}", names(&line)));
        if edit == Edit::AddVariation {
            let editor = self.editor.add_variation(&line);
            answers(&editor, &self.model.add_variation(&line))
        } else {
            let editor = self.editor.follow_line(&line);
            answers(&editor, &self.model.follow_line(&line))
        }
    }

    fn use_game(&mut self, edit: Edit, random: &mut Random) -> Answers {
        let other = self.choose_game(random);
        self.story.push(format!("{edit:?} {}", written(&other)));
        let (content, citation) = (Content::of(&other), other.citation());
        if edit == Edit::InsertGame {
            let editor = self.editor.insert_game(&other);
            let editor = editor.map(|place| place.map(|place| place.0));
            answers(&editor, &self.model.insert_game(&content, &citation))
        } else if edit == Edit::AddNotes {
            let editor = self.editor.add_notes(&other);
            answers(&editor, &self.model.add_notes(&content))
        } else {
            let editor = self.editor.cite_game(&other);
            answers(&editor, &self.model.cite(&citation))
        }
    }

    fn set_start(&mut self, random: &mut Random) -> Answers {
        let written: WrittenPosition = STARTS[random.below(3)].parse().unwrap();
        let start = written.check(CastlingRules::Standard, &[]).unwrap();
        self.story.push(format!("set start {}", start.fen()));
        let editor = self.editor.set_start_position(start.clone());
        answers(&editor, &self.model.set_start(&start).map(|_| ()))
    }

    fn comment_here(&mut self, edit: Edit, random: &mut Random) -> Answers {
        let text = self.choose_text(random);
        self.story.push(format!("{edit:?} {:?}", shortened(&text)));
        if edit == Edit::SetComment {
            let editor = self.editor.set_comment(&text);
            answers(&editor, &self.model.set_comment(&text).map(|_| ()))
        } else {
            let (_, shapes) = split(&text);
            let editor = self.editor.set_shapes(&shapes);
            let model = self.model.set_shapes(&shape_names(&shapes));
            answers(&editor, &model.map(|_| ()))
        }
    }

    fn comment_at(&mut self, edit: Edit, random: &mut Random) -> Answers {
        let has_several = |node: &Node| node.before.len().max(node.after.len()) > 1;
        let place = self.choose_place_with(random, |_, node| has_several(node));
        let text = self.choose_text(random);
        let is_one = edit == Edit::ChangeOneComment;
        let number = random.below(4).checked_sub(1).filter(|_| is_one);
        let is_before = edit == Edit::SetCommentBefore || is_one && random.below(2) == 0;
        self.story.push(format!(
            "{edit:?} {place:?}, before {is_before}, number {number:?}, {:?}",
            shortened(&text)
        ));
        let node = self.model.now.game.node_at(&place);
        let is_behind_hidden = node
            .zip(number)
            .is_some_and(|(node, number)| is_behind_hidden(node, is_before, number));
        let (at, editor) = (Place(place.clone()), &mut self.editor);
        let editor = if is_one {
            editor.edit_move_comment(&at, &text, is_before, number)
        } else if is_before {
            editor.set_comment_before_at(&at, &text)
        } else {
            editor.set_move_comment_at(&at, &text)
        };
        let model = self
            .model
            .edit_move_comment(&place, &text, is_before, number);
        if is_behind_hidden && model.is_ok() {
            self.count("ChangeOneComment", "behind-hidden");
        }
        answers(&editor, &model.map(|_| ()))
    }

    fn set_times(&mut self, random: &mut Random) -> Answers {
        let has_several = |node: &Node| node.after.concat().matches("[%clk ").count() > 1;
        let place = self.choose_place_with(random, |_, node| has_several(node));
        let node = self.model.now.game.node_at(&place);
        let has_several = node.is_some_and(has_several);
        let has_empty = node.is_some_and(|node| node.after.iter().any(String::is_empty));
        let [clock, elapsed] = [0, 1].map(|_| TIMES[random.below(10)]);
        let story = format!("set times {place:?} {:?} {:?}", clock.0, elapsed.0);
        self.story.push(story);
        let at = Place(place.clone());
        let editor = self.editor.set_move_times_at(&at, clock.0, elapsed.0);
        let model = self.model.set_times(&place, [clock.1, elapsed.1]);
        let situations = [(has_several, "several"), (has_empty, "beside-empty")];
        for (is_there, what) in situations {
            if is_there && clock.1 == Some("") && model.is_ok() {
                self.count("SetTimes", &format!("clears-{what}"));
            }
        }
        answers(&editor, &model.map(|_| ()))
    }

    fn mark_novelty(&mut self, random: &mut Random) -> Answers {
        let (ply, text) = (random.below(3), self.choose_text(random));
        let node = self.model.now.game.moves.get(ply);
        let known = node.and_then(|node| node.after.first());
        let known = known.filter(|_| random.below(3) == 0).cloned();
        let text = known.unwrap_or(text);
        let story = format!("mark novelty {ply} {:?}", shortened(&text));
        self.story.push(story);
        let editor = self.editor.mark_novelty(ply, &text);
        answers(&editor, &self.model.mark_novelty(ply, &text).map(|_| ()))
    }

    fn mark_mistake(&mut self, random: &mut Random) -> Answers {
        let main: Vec<usize> = self
            .model
            .now
            .game
            .moves
            .iter()
            .map(|node| node.id)
            .collect();
        let ply = random.below(u16::try_from(main.len() + 2).unwrap());
        let before = ply.checked_sub(1).and_then(|ply| main.get(ply));
        let line = self.choose_line(before.copied(), random);
        let symbol = u8::try_from(random.below(6) + 1).unwrap();
        let value = (random.below(2) == 0).then(|| EVALUATIONS[random.below(7)]);
        let story = format!("mark mistake {ply} ${symbol} {} {value:?}", names(&line));
        self.story.push(story);
        let glyph = MoveSymbol::from_glyph(AnnotationSymbol(symbol)).unwrap();
        let editor = self
            .editor
            .mark_mistake(ply, glyph, &line, value.map(|(value, _)| value));
        let value = value.map(|(_, text)| text);
        let model = self.model.mark_mistake(ply, symbol, &line, value);
        answers(&editor, &model.map(|_| ()))
    }

    /// The edits without an answer. Only the count of the changes tells what they did.
    fn change_silently(&mut self, edit: Edit, random: &mut Random) -> Answers {
        let earlier = self.editor.edit_revision();
        let model = if edit == Edit::TakeBackMistakes {
            self.story.push("take back mistakes".to_owned());
            self.editor.take_back_mistakes();
            let (changed, stays) = self.model.take_back_mistakes();
            for reason in stays {
                self.count("TakeBackMistakes", reason);
            }
            changed
        } else if edit == Edit::SetResult {
            let (result, text) = RESULTS[random.below(4)];
            self.story.push(format!("set result {text}"));
            self.editor.set_result(result);
            self.model.set_result(result, text)
        } else {
            let values: Vec<_> = (0..random.below(8))
                .map(|_| (random.below(3) > 0).then(|| EVALUATIONS[random.below(7)]))
                .collect();
            self.story.push(format!("record {values:?}"));
            let given: Vec<_> = values.iter().map(|v| v.map(|(value, _)| value)).collect();
            self.editor.record_evaluations(&given);
            let texts: Vec<_> = values.iter().map(|v| v.map(|(_, text)| text)).collect();
            self.model.record_evaluations(&texts)
        };
        answers(&(self.editor.edit_revision() != earlier), &model)
    }

    fn set_tag(&mut self, random: &mut Random) -> Answers {
        let order = random.below(6);
        let tag = TAGS[order];
        let text = if tag == EditableTag::Date {
            DATES[random.below(12)]
        } else {
            TAG_VALUES[random.below(8)]
        };
        self.story
            .push(format!("set tag {} {text:?}", ROSTER[order]));
        let editor = self.editor.set_tag(tag, text);
        answers(&editor, &self.model.set_tag(order, text).map(|_| ()))
    }

    fn set_symbol(&mut self, edit: Edit, random: &mut Random) -> Answers {
        let (is_here, place) = self.choose_target(random, |_, node| !node.symbols.is_empty());
        let (at, editor) = (Place(place.clone()), &mut self.editor);
        if edit == Edit::SetMoveSymbol {
            let number = [1, 2, 3, 4, 5, 6].get(random.below(8)).copied();
            self.story.push(format!("{edit:?} {place:?} {number:?}"));
            let symbol = number.and_then(|n| MoveSymbol::from_glyph(AnnotationSymbol(n)));
            let editor = if is_here {
                editor.set_move_symbol(symbol)
            } else {
                editor.set_move_symbol_at(&at, symbol)
            };
            answers(
                &editor,
                &self.model.set_judgement(&place, number).map(|_| ()),
            )
        } else {
            let numbers = [10, 13, 14, 15, 16, 17, 18, 19];
            let number = numbers.get(random.below(10)).copied();
            self.story.push(format!("{edit:?} {place:?} {number:?}"));
            let symbol = number.and_then(|n| PositionSymbol::from_glyph(AnnotationSymbol(n)));
            let editor = if is_here {
                editor.set_position_symbol(symbol)
            } else {
                editor.set_position_symbol_at(&at, symbol)
            };
            answers(
                &editor,
                &self.model.set_assessment(&place, number).map(|_| ()),
            )
        }
    }

    fn change_lines(&mut self, edit: Edit, random: &mut Random) -> Answers {
        let is_promote = edit == Edit::Promote;
        let (is_here, place) =
            self.choose_target(random, |spot, _| is_promote && spot.depth() == 1);
        self.story.push(format!("{edit:?} {place:?}"));
        let (at, editor) = (Place(place.clone()), &mut self.editor);
        if edit == Edit::Promote {
            let editor = if is_here {
                editor.promote()
            } else {
                editor.promote_at(&at)
            };
            answers(&editor, &self.model.promote(&place).map(|_| ()))
        } else if edit == Edit::DeleteVariation {
            let editor = if is_here {
                editor.delete_variation()
            } else {
                editor.delete_variation_at(&at)
            };
            answers(&editor, &self.model.delete_variation(&place).map(|_| ()))
        } else {
            let editor = if is_here {
                editor.delete_rest();
                Ok(())
            } else {
                editor.delete_rest_at(&at)
            };
            answers(&editor, &self.model.delete_rest(&place).map(|_| ()))
        }
    }

    /// Opens the game in a new editor that goes on with the count of the changes.
    fn reopen(&mut self) -> Answers {
        self.story.push("open the game again".to_owned());
        let old = mem::replace(&mut self.editor, GameEditor::new(game(SOURCES[0])));
        let revision = old.edit_revision();
        self.editor = GameEditor::counting_from(old.into_game(), revision);
        self.model = Model::new(self.model.now.game.clone(), self.model.revision);
        answers(&(), &())
    }

    /// Makes some edits as one. They are compared one by one as well. Now and then the last one
    /// deletes all moves, so that a step can take back what it did.
    fn make_in_one_step(&mut self, random: &mut Random) -> Result<Answers, String> {
        self.story.push("in one step:".to_owned());
        let (is_refused, deletes_all) = (random.below(4) == 0, random.below(3) == 0);
        let end = || if is_refused { Err("refused") } else { Ok(()) };
        let steps: Vec<_> = (0..random.below(4))
            .map(|_| Step::choose(random, Kind::Usual))
            .collect();
        let steps = steps.into_iter().filter(|step| step.edit != Edit::Reopen);
        // The inner session borrows all but the editor, which the real editor lends it.
        let mut inner = Session::new(game(SOURCES[0]), mem::take(&mut self.others), Kind::Usual);
        inner.model = Model::new(self.model.now.game.clone(), 0);
        inner.model.now = self.model.now.clone();
        mem::swap(&mut inner.story, &mut self.story);
        mem::swap(&mut inner.tally, &mut self.tally);
        let mut told = Ok(());
        let editor = self.editor.in_one_step(|editor| {
            mem::swap(editor, &mut inner.editor);
            told = steps.into_iter().try_for_each(|step| inner.take(step));
            if deletes_all && told.is_ok() {
                inner.story.push("delete all moves".to_owned());
                let deleted = inner.editor.delete_rest_at(&Place::default());
                let model = inner.model.delete_rest(&[]).map(|_| ());
                told = same("answer", &deleted, &model).and_then(|()| inner.compare());
            }
            mem::swap(editor, &mut inner.editor);
            end()
        });
        (self.others, self.story, self.tally) = (inner.others, inner.story, inner.tally);
        told?;
        let was_busy = inner.model.revision > 0;
        let model = self.model.edit(|state| {
            *state = inner.model.now;
            end()
        });
        if was_busy && deletes_all && model == Ok(false) {
            self.count("InOneStep", "taken-back");
        }
        self.story.push("end of the step".to_owned());
        Ok(answers(&editor, &model.map(|_| ())))
    }
}
