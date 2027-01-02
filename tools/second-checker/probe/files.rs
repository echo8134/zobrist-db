use super::{emit, one};
use std::borrow::Cow;
use std::io;
use std::path::Path;
use zobrist_core::pgn;
use zobrist_store::*;

pub fn change(path: &Path, args: &[String]) {
    let root = path.parent().unwrap();
    let history = PgnHistory {
        root,
        captured_at: args[0].parse().unwrap(),
    };
    let number = || args[2].parse().unwrap();
    match args[1].as_str() {
        "save" => {
            let (n, w) = add_pgn_game(path, &one(&args[2]), Some(history)).unwrap();
            assert!(w.is_none());
            println!("saved {n}");
        }
        "several" => {
            let (n, w) = add_pgn_games::<io::Error>(path, Some(history), |save| {
                for file in &args[2..] {
                    save(&one(file))?;
                }
                Ok(())
            })
            .unwrap();
            assert!(w.is_none());
            println!("saved {n}");
        }
        "batch" => {
            let mut batch = PgnBatch::for_task(&Default::default()).unwrap();
            for text in &args[2..] {
                batch.push(text).unwrap();
            }
            let (n, w) = batch.append_to(path, Some(history)).unwrap();
            assert!(w.is_none());
            println!("saved {n}");
        }
        "replace" | "stale" => {
            let result = replace_pgn_game(
                path,
                number(),
                &one(&args[3]),
                Some(&one(&args[4])),
                Some(history),
            );
            if args[1] == "stale" {
                println!(
                    "{:?}",
                    PgnWriteConflict::from_io_error(&result.unwrap_err()).unwrap()
                );
            } else {
                assert!(result.unwrap().is_none());
            }
        }
        "delete" => {
            let (_, _, version) = list_pgn_games(path).unwrap();
            let target = delete_pgn_game(path, number(), &version, history).unwrap();
            println!("{}", target.display());
        }
        "restore" => {
            let n = args[2].parse().unwrap();
            let stamp = prepare_pgn_restore(path, root, n).unwrap();
            restore_pgn_state(path, history, n, &stamp).unwrap();
        }
        "cancel" => {
            let error = add_pgn_games::<io::Error>(path, Some(history), |save| {
                save(&one(&args[2]))?;
                Err(io::Error::other("cancelled"))
            })
            .unwrap_err();
            println!("{error}");
        }
        "inspect" => {
            println!("{}", resolve_file(path).unwrap().display());
            for state in pgn_states(path, root).unwrap() {
                let info = state.details.unwrap();
                println!("{} {} {}", state.number, info.captured_at, info.length);
            }
            return;
        }
        "read" => {
            let mut written = Vec::new();
            let mut out = PgnExport::new(&mut written);
            let mut report = PgnReport::default();
            read_pgn_entries(
                std::fs::File::open(path).unwrap(),
                |e| e,
                |entry| {
                    assert!(problem_line(&entry).is_none());
                    assert!(report.count(&entry).is_none());
                    let pgn::Entry::Game { number, game, .. } = entry else {
                        panic!()
                    };
                    assert!(out.push(&game)?.is_none());
                    emit(&game, io::stdout());
                    let single = read_pgn_game(path, number.try_into().unwrap())
                        .unwrap()
                        .unwrap();
                    emit(&single, io::stdout());
                    Ok(())
                },
            )
            .unwrap();
            let export = out.finish().unwrap();
            print!("!{}", String::from_utf8(written).unwrap());
            println!(
                "@{} {} {} {} {} {} {:?}",
                report.games,
                report.main_line_moves,
                report.problems,
                report.comments,
                export.games,
                export.problems,
                export.first_problem
            );
            return;
        }
        _ => panic!(),
    }
}

fn lower(text: &str) -> Option<Cow<'_, str>> {
    text.strip_prefix("id/")
        .map(|id| Cow::Owned(id.to_ascii_lowercase()))
}

pub fn download(path: &Path, args: &[String]) {
    let key = match args[0].as_str() {
        "primary" => GameKey(&[("Link", lower)]),
        "fallback" => GameKey(&[
            ("Link", lower),
            ("Site", |s| s.strip_prefix("web/").map(Cow::Borrowed)),
            ("Event", |s| Some(Cow::Borrowed(s))),
        ]),
        "exact" => GameKey(&[("Round", |s| Some(Cow::Borrowed(s)))]),
        "none" => GameKey(&[]),
        _ => panic!(),
    };
    let mut batch = PgnBatch::new().unwrap();
    for record in &args[1..] {
        let game = pgn::read_single_game(record.as_bytes()).unwrap().game;
        println!("key {}", key.of(&game).as_deref().unwrap_or("-"));
        batch.push(record).unwrap();
    }
    let id = path.exists().then(|| Database::open(path).unwrap().id());
    match batch.add_new_to_database(path, id, key, |db| {
        for game in db.games().unwrap() {
            emit(&game.unwrap(), io::stdout());
        }
        Ok(())
    }) {
        Ok(r) => println!("@{} {} {}", r.added, r.skipped, r.left_out),
        Err(e) => println!("@{:?}", e.kind()),
    }
}

pub fn resume(path: &Path, next: &str) {
    use std::fs::File;
    let mut original = Database::from_file(File::open(path).unwrap()).unwrap();
    let before = original.state().unwrap();
    println!("{:?}", original.file_identity().unwrap());
    assert!(Database::newest_state(path).unwrap() == before);
    let save = append_database_game_to(path, original.id(), &one(next)).unwrap();
    assert!(save.sync_error.is_none());
    let after = Database::open(path).unwrap();
    assert!(original.state().unwrap() == before);
    assert!(after.state().unwrap() != before && Database::newest_state(path).unwrap() != before);
    println!(
        "{} {} {}",
        save.number,
        after.continues(&original),
        original.continues(&after)
    );
    for g in original.games().unwrap() {
        emit(&g.unwrap(), io::stdout());
    }
    for g in after.games_starting_at(2.try_into().unwrap()).unwrap() {
        emit(&g.unwrap(), io::stdout());
    }
}

pub fn import(path: &Path, args: &[String]) {
    use std::sync::atomic::AtomicBool;
    let task = PendingWrite::default();
    let source = Path::new(&args[1]);
    let ready = || !path.exists();
    let report = |line: Option<String>| {
        println!("diagnostics {}", line.is_some());
        Ok(())
    };
    let (result, before) = match args[0].as_str() {
        "text" => import_pgn_text_for_task(
            &std::fs::read_to_string(source).unwrap(),
            path,
            &task,
            ready,
        ),
        "export" => {
            import_pgn_export_for_task(&std::fs::read(source).unwrap(), path, &task, report, ready)
        }
        "zip" => {
            for (name, crc) in zip_pgns(source).unwrap() {
                println!("{name} {crc}");
            }
            import_pgn_for_task(
                source,
                Some((&args[2], args[3].parse().unwrap())),
                path,
                &task,
                report,
                ready,
            )
        }
        "zstd" => import_pgn_for_task(source, None, path, &task, report, ready),
        "compose" => {
            let paths = args[1..].iter().map(Into::into).collect::<Vec<_>>();
            println!("{}", compose_collection(&paths, path, &task).unwrap());
            task.finish();
            return;
        }
        "publish" => {
            publish_new(source, path).unwrap();
            assert!(publish_new(Path::new(&args[2]), path).is_err());
            return;
        }
        "cancel" => {
            task.abandon();
            assert!(task.check().is_err() && !task.try_abandon());
            assert!(
                import_pgn_text_for_task(
                    &std::fs::read_to_string(source).unwrap(),
                    path,
                    &task,
                    ready
                )
                .is_err()
            );
            task.finish_abandoning();
            assert!(task.begin_publication().is_err());
            let task = PendingWrite::default();
            assert!(task.try_abandon());
            task.finish_abandoning();
            let task = PendingWrite::default();
            task.check().unwrap();
            task.begin_publication().unwrap();
            assert!(!task.try_abandon());
            task.finish();
            assert!(task.begin_publication().is_err());
            return;
        }
        _ => panic!(),
    }
    .unwrap();
    println!(
        "{before} {} {} {} {:?}",
        result.games,
        result.main_line_moves,
        result.problems,
        task.pgn_progress()
    );
    task.finish();
    let mut stopped = Database::open(path)
        .unwrap()
        .stopped_by(AtomicBool::new(true).into());
    assert!(matches!(
        stopped.game(1.try_into().unwrap()),
        Err(OpenError::Stopped)
    ));
}
