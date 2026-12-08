use zerith_sessions::{NewMessage, Role, SessionSource, Store};

#[test]
fn a_typed_password_leaves_the_stored_prompt_and_the_search_index() {
    let s = Store::open_in_memory().unwrap();
    let sess = s.create_session("pve", SessionSource::Native).unwrap();
    let id = s
        .append(
            &sess.id,
            &NewMessage::new(
                Role::User,
                "acesse o pve 10.0.0.5 usuario root senha Xk9pQz7w e liste as vms",
            ),
        )
        .unwrap();
    assert_eq!(s.search_messages("Xk9pQz7w", 10).unwrap().len(), 1);

    let changed = s
        .mask_in_message(&sess.id, id, &["Xk9pQz7w".to_string()])
        .unwrap();
    assert!(changed);
    let msgs = s.messages(&sess.id, 100, 0).unwrap();
    let stored = &msgs.iter().find(|m| m.id == id).unwrap().content;
    assert_eq!(
        stored,
        "acesse o pve 10.0.0.5 usuario root senha [redacted] e liste as vms"
    );
    assert!(s.search_messages("Xk9pQz7w", 10).unwrap().is_empty());
    assert_eq!(s.search_messages("vms", 10).unwrap().len(), 1);

    // Nothing to mask, or another session's row: untouched.
    assert!(!s
        .mask_in_message(&sess.id, id, &["nada-aqui".to_string()])
        .unwrap());
    assert!(!s
        .mask_in_message("outra", id, &["root".to_string()])
        .unwrap());
}
