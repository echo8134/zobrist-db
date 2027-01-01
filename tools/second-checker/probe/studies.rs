use std::path::Path;
use std::sync::atomic::AtomicBool;
use zobrist_core::game::Move;
use zobrist_core::rules::{ChessMove, ChessPosition, WrittenMove};
use zobrist_store::{Condition, Database, Novelty, OpeningLine, PlayerRecord};

fn record(r: PlayerRecord) -> String {
    format!(
        "{}/{}/{}/{}/{}",
        r.games,
        r.wins,
        r.draws,
        r.losses,
        r.last_year.unwrap_or(0)
    )
}
fn line(l: OpeningLine) -> String {
    format!("{}:{}", l.plies, l.text)
}
fn moves(p: &ChessPosition, ms: &[ChessMove]) -> String {
    let mut names: Vec<_> = ms.iter().map(|&m| p.notation(m)).collect();
    names.sort();
    names.join(",")
}

pub fn run(path: &Path) {
    let mut db = Database::open(path).unwrap();
    let games = db.games().unwrap().collect::<Result<Vec<_>, _>>().unwrap();
    for conditions in [vec![], vec![Condition::Years(2019..=2021)]] {
        let prep = db.preparation("A", &conditions).unwrap();
        for side in [prep.white, prep.black] {
            println!("side {}", record(side.record));
            for o in side.openings {
                println!(
                    "opening {} {} {} {}",
                    o.name.unwrap_or("-"),
                    record(o.record),
                    line(o.moves),
                    line(o.most_played)
                );
                for v in o.variations {
                    println!(
                        "variation {} {} {}",
                        v.name.unwrap_or("-"),
                        record(v.record),
                        line(v.moves)
                    );
                }
                for row in o.latest {
                    println!("latest {} {} {}", row.number, row.date, row.result);
                }
            }
        }
    }
    for result in db
        .novelties(&games, &AtomicBool::new(false))
        .unwrap()
        .unwrap()
    {
        match result {
            Novelty::Move {
                ply,
                notation,
                earlier,
                latest,
            } => println!(
                "new {ply} {notation} {earlier} {} {}",
                latest.number, latest.date
            ),
            other => println!("{other:?}"),
        }
    }
    assert!(
        db.novelties(&games, &AtomicBool::new(true))
            .unwrap()
            .is_none()
    );

    let mut positions = vec![ChessPosition::default()];
    for line in ["e4", "e4 c5", "e4 c5 c3", "e4 e5", "e4 e5 Nf3", "d4", "f4"] {
        let mut p = ChessPosition::default();
        for san in line.split_whitespace() {
            p.play(san.parse::<WrittenMove>().unwrap().to_move(&p).unwrap());
        }
        positions.push(p);
    }
    let lines = db.repertoire_lines(&positions).unwrap();
    let found: Vec<_> = db.repertoire_positions(&positions).unwrap().collect();
    println!("sets {} {}", lines.len(), found.len());
    for p in &positions {
        println!(
            "repertoire {} {} {}",
            found.contains(&p),
            lines.get(p).map_or_else(|| "-".into(), |ms| moves(p, ms)),
            moves(p, &db.repertoire_moves(p).unwrap())
        );
    }
    let mut pairs = Vec::new();
    for g in games.iter().take(5) {
        for s in g.steps() {
            let Move::Legal(m) = s.node().played() else {
                panic!()
            };
            pairs.push((s.position_before().clone(), m));
        }
    }
    for c in db.reference_counts(&pairs).unwrap() {
        println!("reference {} {} {}", c.reached, c.continued, c.played);
    }
}
