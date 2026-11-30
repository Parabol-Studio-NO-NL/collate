use std::time::Duration;

use designcraft_collab_core::{Event, Identity, Session, hub::HubClient, hub::HubListener};

use super::*;

fn hub(dir: &Path) -> Hub {
    Hub::open(dir, false, false, Mailer::Outbox(dir.join("outbox"))).unwrap()
}

/// The code in the newest message the hub wrote for `address`.
fn mailed_code(dir: &Path, address: &str) -> String {
    let mut messages: Vec<_> = fs::read_dir(dir.join("outbox")).unwrap().map(|entry| entry.unwrap().path()).collect();
    messages.sort();
    let newest = messages.iter().rev().find(|path| path.to_string_lossy().contains(address)).unwrap();
    let text = fs::read_to_string(newest).unwrap();
    text.split_whitespace().find(|word| word.len() == 6 && word.chars().all(|c| c.is_ascii_digit())).unwrap().to_owned()
}

fn sign_in(hub: &mut Hub, dir: &Path, device: ActorId, address: &str, display: &str) {
    hub.answer(device, &Request::SignIn { email: address.into(), name: display.into() }, &[]).unwrap();
    let code = mailed_code(dir, address);
    hub.answer(device, &Request::Verify { email: address.into(), name: String::new(), code }, &[]).unwrap();
}

fn teams(response: Response) -> Vec<Team> {
    match response {
        Response::Session { account: Some(_), teams, .. } => teams,
        other => panic!("expected a signed-in session, got {other:?}"),
    }
}

fn sample_document() -> Vec<u8> {
    let document = designcraft_doc::Document::new(&designcraft_doc::build::NewDocument::default());
    let mut bytes = std::io::Cursor::new(Vec::new());
    designcraft_format::write(&mut bytes, &document, None).unwrap();
    bytes.into_inner()
}

#[test]
fn a_code_signs_in_only_the_device_that_asked_and_only_while_guesses_last() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = hub(dir.path());
    let (asker, other) = (Identity::generate().actor(), Identity::generate().actor());
    hub.answer(asker, &Request::SignIn { email: " Anna@Example.org ".into(), name: "Anna".into() }, &[]).unwrap();
    let code = mailed_code(dir.path(), "anna@example.org");
    // Someone who learns the code cannot use it from their own machine, and trying spends it.
    assert!(hub.answer(other, &Request::Verify { email: "anna@example.org".into(), name: String::new(), code: code.clone() }, &[]).is_err());
    assert!(hub.answer(asker, &Request::Verify { email: "anna@example.org".into(), name: String::new(), code }, &[]).is_err());
    assert!(matches!(hub.answer(asker, &Request::Me, &[]).unwrap(), Response::Session { account: None, .. }));

    // A fresh code works once for the asker, after wrong guesses within the limit.
    hub.codes.clear();
    hub.answer(asker, &Request::SignIn { email: "anna@example.org".into(), name: "Anna".into() }, &[]).unwrap();
    let code = mailed_code(dir.path(), "anna@example.org");
    let wrong = if code == "000000" { "000001" } else { "000000" };
    assert!(hub.answer(asker, &Request::Verify { email: "anna@example.org".into(), name: String::new(), code: wrong.into() }, &[]).is_err());
    assert!(
        teams(hub.answer(asker, &Request::Verify { email: "anna@example.org".into(), name: String::new(), code: code.clone() }, &[]).unwrap())
            .is_empty()
    );
    assert!(hub.answer(asker, &Request::Verify { email: "anna@example.org".into(), name: String::new(), code }, &[]).is_err(), "a used code is gone");
}

#[test]
fn an_address_that_could_leave_the_outbox_or_reach_a_shell_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = hub(dir.path());
    let device = Identity::generate().actor();
    for address in [
        "../../outside@studio.example",
        "a/b@studio.example",
        "anna@studio.example; rm",
        "anna@$(id).example",
        "anna@studio",
        "@studio.example",
        "a b@studio.example",
    ] {
        assert!(hub.answer(device, &Request::SignIn { email: address.into(), name: "Anna".into() }, &[]).is_err(), "{address}");
    }
    assert!(!dir.path().join("outbox").exists(), "nothing was written for a refused address");
}

#[test]
fn a_team_and_its_documents_are_seen_by_its_members_only_and_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = hub(dir.path());
    let (owner, invited, outsider) = (Identity::generate().actor(), Identity::generate().actor(), Identity::generate().actor());
    sign_in(&mut hub, dir.path(), owner, "lead@studio.example", "Lead");
    sign_in(&mut hub, dir.path(), outsider, "else@other.example", "Someone Else");
    let team = teams(hub.answer(owner, &Request::CreateTeam { name: "Book team".into() }, &[]).unwrap()).remove(0);
    // Inviting an address is enough: the team is there when that person first signs in.
    hub.answer(owner, &Request::Invite { team: team.id.clone(), email: "second@studio.example".into() }, &[]).unwrap();
    assert!(mailed_code_exists(dir.path(), "second@studio.example"));
    sign_in(&mut hub, dir.path(), invited, "second@studio.example", "Second");
    let seen = teams(hub.answer(invited, &Request::Me, &[]).unwrap());
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].members.iter().filter(|member| member.owner).count(), 1);

    let published = hub.answer(owner, &Request::Publish { team: team.id.clone(), title: "Chapter one".into() }, &sample_document()).unwrap();
    let Response::Published(document) = published else { panic!("{published:?}") };
    let titles = |hub: &mut Hub, device| match hub.answer(device, &Request::Documents { team: team.id.clone() }, &[]) {
        Ok(Response::Documents { documents, .. }) => documents.into_iter().map(|d| d.title).collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    // A teammate sees a document once it is shared with them, and not before.
    assert!(titles(&mut hub, invited).is_empty());
    assert!(hub.wake(invited, &document.id).is_err());
    assert!(hub.answer(invited, &Request::Share { document: document.id.clone(), email: "second@studio.example".into(), allow: true }, &[]).is_err());
    hub.answer(owner, &Request::Share { document: document.id.clone(), email: "second@studio.example".into(), allow: true }, &[]).unwrap();
    assert_eq!(titles(&mut hub, invited), ["Chapter one"]);
    hub.wake(invited, &document.id).unwrap();
    // Someone outside the team cannot be given a document, and sees nothing of the team.
    assert!(hub.answer(owner, &Request::Share { document: document.id.clone(), email: "else@other.example".into(), allow: true }, &[]).is_err());
    for stranger in [outsider, Identity::generate().actor()] {
        assert!(hub.answer(stranger, &Request::Documents { team: team.id.clone() }, &[]).is_err());
        assert!(hub.wake(stranger, &document.id).is_err());
        assert!(hub.answer(stranger, &Request::Publish { team: team.id.clone(), title: "x".into() }, &sample_document()).is_err());
    }
    // A member cannot remove the owner; the owner can remove the member, who then sees nothing.
    assert!(hub.answer(invited, &Request::RemoveMember { team: team.id.clone(), email: "lead@studio.example".into() }, &[]).is_err());
    hub.save().unwrap();
    drop(hub);

    let mut hub = super::tests::hub(dir.path());
    assert_eq!(titles(&mut hub, invited), ["Chapter one"], "sharing survives a restart");
    hub.answer(owner, &Request::RemoveMember { team: team.id.clone(), email: "second@studio.example".into() }, &[]).unwrap();
    assert!(teams(hub.answer(invited, &Request::Me, &[]).unwrap()).is_empty());
    assert!(hub.wake(invited, &document.id).is_err());
    assert_eq!(titles(&mut hub, owner), ["Chapter one"]);
}

fn pass(response: Result<Response, String>) -> String {
    match response {
        Ok(Response::Pass { code, .. }) => code,
        other => panic!("expected a code, got {other:?}"),
    }
}

#[test]
fn a_code_from_a_teammate_signs_a_member_in_once_without_mail() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = hub(dir.path());
    let (lead, laptop, second, stranger) =
        (Identity::generate().actor(), Identity::generate().actor(), Identity::generate().actor(), Identity::generate().actor());
    // The first person signs in with the code the hub prints, which then stops working.
    let setup = hub.setup_code().unwrap();
    let verify = |email: &str, code: &str| Request::Verify { email: email.into(), name: "Someone".into(), code: code.into() };
    teams(hub.answer(lead, &verify("lead@studio.example", &setup.to_lowercase()), &[]).unwrap());
    assert!(hub.setup_code().is_none());
    assert!(hub.answer(stranger, &verify("else@other.example", &setup), &[]).is_err(), "the setup code is spent");

    let team = teams(hub.answer(lead, &Request::CreateTeam { name: "Book team".into() }, &[]).unwrap()).remove(0);
    let pass_for = |email: &str| Request::Pass { team: team.id.clone(), email: email.into() };
    assert!(hub.answer(lead, &pass_for("second@studio.example"), &[]).is_err(), "only for members");
    hub.answer(lead, &Request::Invite { team: team.id.clone(), email: "second@studio.example".into() }, &[]).unwrap();
    let code = pass(hub.answer(lead, &pass_for("second@studio.example"), &[]));
    // It is the address's code alone, and it works once, from any computer.
    assert!(hub.answer(stranger, &verify("else@other.example", &code), &[]).is_err());
    assert_eq!(teams(hub.answer(second, &verify("second@studio.example", &code.replace('-', " ")), &[]).unwrap()).len(), 1);
    assert!(hub.answer(stranger, &verify("second@studio.example", &code), &[]).is_err(), "a used code is gone");

    // A member cannot make a code that signs a new computer in as someone else, only as themselves.
    assert!(hub.answer(second, &pass_for("lead@studio.example"), &[]).is_err());
    let own = pass(hub.answer(lead, &pass_for("lead@studio.example"), &[]));
    // Wrong guesses throw a code away before it can be found.
    for _ in 0..CODE_ATTEMPTS {
        assert!(hub.answer(stranger, &verify("lead@studio.example", "AAAAA-AAAAA"), &[]).is_err());
    }
    assert!(hub.answer(laptop, &verify("lead@studio.example", &own), &[]).is_err());
    let own = pass(hub.answer(lead, &pass_for("lead@studio.example"), &[]));
    hub.save().unwrap();
    drop(hub);
    let mut hub = super::tests::hub(dir.path());
    teams(hub.answer(laptop, &verify("lead@studio.example", &own), &[]).unwrap());
    assert!(!fs::read_to_string(dir.path().join("hub.json")).unwrap().contains(&own), "codes are kept only as digests");
}

fn mailed_code_exists(dir: &Path, address: &str) -> bool {
    fs::read_dir(dir.join("outbox")).unwrap().any(|entry| entry.unwrap().path().to_string_lossy().contains(address))
}

#[test]
fn opening_a_published_document_wakes_a_room_an_editor_can_enter() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = hub(dir.path());
    let listener = HubListener::bind(Identity::generate(), false, 0).unwrap();
    let device = Identity::generate();
    let deadline = Instant::now() + Duration::from_secs(30);
    // Run the hub the way its main loop does until `done` has an answer.
    let serve = |hub: &mut Hub, done: &mut dyn FnMut(&Hub) -> bool| {
        while !done(hub) {
            while let Some(call) = listener.try_call() {
                hub.handle(call);
            }
            std::thread::sleep(hub.tick().min(Duration::from_millis(5)));
            assert!(Instant::now() < deadline, "the hub did not answer in time");
        }
    };
    let mut address = None;
    serve(&mut hub, &mut |_| {
        address = listener.address();
        address.is_some()
    });
    let mut client = HubClient::connect(&address.unwrap(), Identity::from_bytes(&device.to_bytes())).unwrap();
    let ask = |hub: &mut Hub, client: &mut HubClient, request: Request, body: Vec<u8>| {
        client.send_with_body(request, body);
        let mut reply = None;
        serve(hub, &mut |_| {
            reply = reply.take().or_else(|| client.try_reply());
            reply.is_some()
        });
        reply.unwrap().1.unwrap()
    };
    ask(&mut hub, &mut client, Request::SignIn { email: "lead@studio.example".into(), name: "Lead".into() }, Vec::new());
    let code = mailed_code(dir.path(), "lead@studio.example");
    ask(&mut hub, &mut client, Request::Verify { email: "lead@studio.example".into(), name: String::new(), code }, Vec::new());
    let team = teams(ask(&mut hub, &mut client, Request::CreateTeam { name: "Book team".into() }, Vec::new())).remove(0);
    let Response::Published(document) =
        ask(&mut hub, &mut client, Request::Publish { team: team.id, title: "Chapter one".into() }, sample_document())
    else {
        panic!("the document was not published")
    };
    let Response::Opened { invitation, .. } = ask(&mut hub, &mut client, Request::Open { document: document.id.clone() }, Vec::new()) else {
        panic!("the document did not open")
    };

    // The way in is a working room: an editor gets a seat, and the hub lists them in the document.
    // The room names its protocol in front of the peer ticket.
    let ticket = &invitation[invitation.find("codesign-peer:").unwrap()..];
    let mut editor = Session::join(ticket, "Lead").unwrap();
    let mut seated = false;
    serve(&mut hub, &mut |hub| {
        while let Some(event) = editor.try_event() {
            match event {
                Event::Ready { .. } => seated = true,
                Event::Failed(error) => panic!("{error}"),
                _ => {}
            }
        }
        seated && hub.rooms.get(&document.id).is_some_and(|room| room.server.people() == ["Lead"])
    });
}
