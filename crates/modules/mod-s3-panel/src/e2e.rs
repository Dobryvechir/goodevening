use super::*;
use gm_core::gm_vfs::{CancelToken, ChangeDir, VfsProvider};
use provider::S3Provider;
use std::io::Read;

fn names(p: &mut S3Provider) -> Vec<String> {
    let mut v: Vec<String> =
        p.list(&CancelToken::new()).unwrap().into_iter().map(|e| if e.is_dir { format!("[{}]", e.name) } else { e.name }).collect();
    v.sort();
    v
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// `GM_S3_TLS_TEST` is an `https://` endpoint: checks that it answers (that
/// the keys are unknown).
#[test]
fn tls() {
    let Ok(endpoint) = std::env::var("GM_S3_TLS_TEST") else { return };
    let c = Client::new(&SavedS3 { endpoint, access_key: "GMTESTNOSUCHKEY".into(), secret_key: "x".into(), ..Default::default() }).unwrap();
    let e = c.buckets().unwrap_err();
    assert_eq!(server_error(&e).map(|e| e.code.as_str()), Some("InvalidAccessKeyId"), "{e}");
}

#[test]
fn round_trip() {
    let Ok(spec) = std::env::var("GM_S3_TEST") else { return };
    let v: Vec<&str> = spec.split('|').collect();
    let saved = SavedS3 { endpoint: v[0].into(), access_key: v[1].into(), secret_key: v[2].into(), exec_token: v[3].into(), ..Default::default() };
    let wrong = Client::new(&SavedS3 { secret_key: "wrong".into(), ..saved.clone() }).unwrap();
    let e = S3Provider::new(Arc::new(wrong), "").err().unwrap();
    assert_eq!(server_error(&e).unwrap().code, "SignatureDoesNotMatch");

    let client = Arc::new(Client::new(&saved).unwrap());
    let mut p = S3Provider::new(client.clone(), "").unwrap();
    let bucket = format!("gm-s3-e2e-{}", std::process::id());
    p.mkdir(&bucket).unwrap();
    assert!(names(&mut p).contains(&format!("[{bucket}]")));
    assert!(p.delete_question(&s(&["x"])).is_some() && !p.delete_after_move());
    assert!(S3Provider::new(client.clone(), &format!("{bucket}/none")).is_err());
    p.change_dir(&bucket).unwrap();
    assert!(names(&mut p).is_empty());
    assert!(p.delete_question(&s(&["x"])).is_none() && p.delete_after_move());

    // Upload a tree: odd names, an empty file, an empty folder, a file in parts.
    let local = std::env::temp_dir().join(&bucket);
    let _ = std::fs::remove_dir_all(&local);
    std::fs::create_dir_all(local.join("tree/inner")).unwrap();
    std::fs::create_dir_all(local.join("tree/empty")).unwrap();
    let odd = "a b+c&'ü%20 =(1)#.txt";
    std::fs::write(local.join("tree").join(odd), "alpha").unwrap();
    std::fs::write(local.join("tree/zero"), "").unwrap();
    let big: Vec<u8> = (0..(33u32 << 20)).map(|i| (i % 251) as u8).collect();
    std::fs::write(local.join("tree/inner/big.bin"), &big).unwrap();
    let mut most = 0;
    p.put_files(&[local.join("tree")], &mut |_, n| {
        most = most.max(n);
        true
    })
    .unwrap();
    assert!(most > 32 << 20, "{most}");
    assert_eq!(names(&mut p), s(&["[tree]"]));

    // Cancelled transfers leave nothing behind.
    let e = p.put_files(&[local.join("tree/inner/big.bin")], &mut |_, n| n < 20 << 20).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::Interrupted);
    assert_eq!(names(&mut p), s(&["[tree]"]));

    // Rename the folder, then download it.
    p.rename("tree", "tree2").unwrap();
    assert!(p.rename("tree2", "tree2/sub/x").is_err());
    assert_eq!(names(&mut p), s(&["[tree2]"]));
    let back = local.join("back");
    std::fs::create_dir_all(&back).unwrap();
    let e = p.get_files(&s(&["tree2"]), &back, &mut |_, n| n < 1 << 20).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::Interrupted);
    p.get_files(&s(&["tree2"]), &back, &mut |_, _| true).unwrap();
    assert_eq!(std::fs::read_to_string(back.join("tree2").join(odd)).unwrap(), "alpha");
    assert_eq!(std::fs::read(back.join("tree2/zero")).unwrap(), b"");
    assert!(std::fs::read(back.join("tree2/inner/big.bin")).unwrap() == big);
    assert!(back.join("tree2/empty").is_dir());
    assert_eq!(std::fs::read_dir(back.join("tree2/inner")).unwrap().count(), 1);

    // Edit through a local copy.
    p.change_dir("tree2").unwrap();
    assert_eq!(names(&mut p), s(&["[empty]", "[inner]", odd, "zero"]));
    let mut f = p.remote_file(odd).unwrap();
    let copy = local.join("copy.txt");
    f.download(&copy).unwrap();
    std::fs::write(&copy, "changed text").unwrap();
    f.upload(&copy).unwrap();
    let mut text = String::new();
    p.open_read(odd).unwrap().read_to_string(&mut text).unwrap();
    assert_eq!(text, "changed text");
    p.open_read("zero").unwrap().read_to_string(&mut text).unwrap();
    assert!(p.open_read("nothing").is_err() && p.change_dir("zero").is_err());

    // A file and a folder with the same name are separate items.
    client.put(&bucket, "tree2/zero/below", b"x", "text/plain", &mut |_| true).unwrap();
    assert_eq!(names(&mut p), s(&["[empty]", "[inner]", "[zero/]", odd, "zero"]));
    p.delete(&s(&["zero"])).unwrap();
    assert_eq!(names(&mut p), s(&["[empty]", "[inner]", "[zero]", odd]));

    // Files: rename, move into a folder, never over another file.
    p.rename(odd, "plain.txt").unwrap();
    assert!(p.rename("plain.txt", "zero/below").is_err());
    p.rename("plain.txt", "zero").unwrap();
    p.change_dir("zero").unwrap();
    assert_eq!(names(&mut p), s(&["below", "plain.txt"]));
    p.change_dir("../inner").unwrap();
    assert_eq!(p.current_dir(), format!("/{bucket}/tree2/inner"));

    // More objects than one page of a listing or one deletion.
    p.change_dir(&format!("/{bucket}")).unwrap();
    p.mkdir("many").unwrap();
    std::thread::scope(|t| {
        for w in 0..4 {
            let (client, bucket) = (&client, &bucket);
            t.spawn(move || (0..260).for_each(|i| client.put(bucket, &format!("many/{w}-{i}"), b"", "text/plain", &mut |_| true).unwrap()));
        }
    });
    p.change_dir("many").unwrap();
    assert_eq!(names(&mut p).len(), 1040);
    p.change_dir("..").unwrap();
    p.delete(&s(&["many"])).unwrap();
    assert_eq!(names(&mut p), s(&["[tree2]"]));

    if client.can_execute() {
        commands(&client, &bucket);
    }

    p.change_dir("..").unwrap();
    p.delete(std::slice::from_ref(&bucket)).unwrap();
    assert!(!names(&mut p).contains(&format!("[{bucket}]")));
    assert!(matches!(p.change_dir("..").unwrap(), ChangeDir::Exit));
    let _ = std::fs::remove_dir_all(&local);
}

fn commands(client: &Client, bucket: &str) {
    let o = client.exec_start(&format!("{bucket}/tree2"), "echo out&& echo err>&2&& exit 3", 10).unwrap();
    assert_eq!((o.status.as_str(), o.stdout.trim(), o.stderr.trim(), o.exit_code), ("finished", "out", "err", Some(3)));
    assert_eq!(client.is_windows().unwrap(), cfg!(windows));

    // The working folder is the folder of the panel.
    let list = if cfg!(windows) { "dir /b" } else { "ls" };
    let o = client.exec_start(&format!("{bucket}/tree2/zero"), list, 10).unwrap();
    // ("below" is not there: the server keeps it elsewhere, as it came next to a file with the folder's name.)
    assert!(o.stdout.contains("plain.txt"), "{}", o.stdout);

    // Input, and a program that is ended.
    let mut o = client.exec_start(".", "sort", 1).unwrap();
    let id = o.session.clone().unwrap();
    client.exec_input(&id, Some("b\na\n")).unwrap();
    client.exec_input(&id, None).unwrap();
    let mut text = String::new();
    while o.session.is_some() {
        o = client.exec_output(&id, 5).unwrap();
        text.push_str(&o.stdout);
    }
    assert_eq!(text.split_whitespace().collect::<Vec<_>>(), ["a", "b"]);
    let id = client.exec_start(".", "sort", 0).unwrap().session.unwrap();
    client.exec_kill(&id).unwrap();
    while client.exec_output(&id, 5).unwrap().session.is_some() {}

    assert_eq!(server_error(&client.exec_start("no/such", "echo", 1).err().unwrap()).unwrap().code, "NoSuchFolder");
}
