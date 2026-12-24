use super::*;

pub(super) const LIST: &str = "* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n* LIST (\\Sent) \"/\" \"Gesendet\"\r\n* LIST (\\Drafts) \"/\" \"Drafts\"\r\n* LIST (\\Trash) \"/\" \"Bin\"\r\n* LIST (\\Noselect) \"/\" \"Root\"\r\n";
pub(super) const HEAD: &str = "Date: Thu, 01 Jan 2026 10:00:00 +0000\r\nFrom: Alice <alice@example.org>\r\nTo: me@example.org, Bob <bob@example.org>\r\nCc: other@example.org\r\nReply-To: reply@example.org\r\nSubject: Update\r\nMessage-ID: <m@example.org>\r\nIn-Reply-To: <m@example.org>\r\nReferences: <p@example.org>\r\n";
fn message() -> String {
    format!(
        "{HEAD}MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=fixture\r\n\r\n--fixture\r\nContent-Type: text/html\r\n\r\n<p>Hello <strong>there</strong></p><script>noise</script>\r\n--fixture\r\nContent-Type: text/plain; name=notes.txt\r\nContent-Disposition: attachment; filename=notes.txt\r\nContent-Transfer-Encoding: base64\r\n\r\nYWJj\r\n--fixture--\r\n"
    )
}
#[derive(Default)]
pub(super) struct Log {
    pub(super) searches: Vec<String>,
    pub(super) append: Vec<Vec<u8>>,
    pub(super) deletes: Vec<String>,
    pub(super) moves: Vec<String>,
    pub(super) stores: Vec<String>,
}
pub(super) async fn mailbox(mut socket: BufReader<Tls>) -> Log {
    login(&mut socket).await;
    let mut log = Log::default();
    let mut folder = String::new();
    let mut flags = vec!["$project".to_owned()];
    let mut created = false;
    loop {
        let l = read(&mut socket).await;
        if l.is_empty() {
            break;
        }
        let (tag, cmd) = l.split_once(' ').unwrap();
        let mut done = format!("{tag} OK completed\r\n");
        if cmd.starts_with("LIST ") {
            write(&mut socket, LIST).await;
            if created {
                write(&mut socket, "* LIST () \"/\" \"Work\"\r\n").await;
            }
        } else if cmd.starts_with("STATUS ") {
            write(
                &mut socket,
                "* STATUS \"INBOX\" (MESSAGES 11 UNSEEN 2 RECENT 1 UIDNEXT 88 UIDVALIDITY 34)\r\n",
            )
            .await;
        } else if let Some(name) = cmd.strip_prefix("SELECT ") {
            folder = name.trim_matches('"').to_owned();
            write(&mut socket,"* 11 EXISTS\r\n* OK [UIDVALIDITY 34] current\r\n* FLAGS (\\Seen \\Flagged $project)\r\n* OK [PERMANENTFLAGS (\\Seen \\Flagged \\*)] permissions\r\n").await;
        } else if cmd == "CAPABILITY" {
            write(&mut socket, "* CAPABILITY IMAP4rev1 UIDPLUS MOVE\r\n").await;
        } else if cmd == "CREATE \"Work\"" {
            created = true;
        } else if cmd.starts_with("UID SEARCH") {
            log.searches.push(cmd.to_owned());
            // Deliberately broken despite nonzero EXISTS.
            write(&mut socket, "* SEARCH\r\n").await;
        } else if cmd.starts_with("FETCH ") || cmd.starts_with("UID FETCH ") {
            let html = "<p>Hello <strong>there</strong></p><script>noise</script>";
            let structure = if cmd.contains("BODYSTRUCTURE") {
                format!(
                    " BODYSTRUCTURE ((\"TEXT\" \"HTML\" NIL NIL NIL \"7BIT\" {} 1)(\"TEXT\" \"PLAIN\" (\"NAME\" \"notes.txt\") NIL NIL \"BASE64\" 4 1 NIL (\"ATTACHMENT\" (\"FILENAME\" \"notes.txt\"))) \"MIXED\")",
                    html.len()
                )
            } else {
                String::new()
            };
            let body = if cmd.contains("BODY.PEEK[1]") {
                Some(("BODY[1]<0>", html.to_owned()))
            } else if cmd.contains("BODY.PEEK[2]") {
                Some(("BODY[2]<0>", "YWJj".to_owned()))
            } else if cmd.contains("BODY.PEEK[]") {
                Some(("BODY[]", message()))
            } else if cmd.contains("BODY.PEEK[HEADER") {
                Some(("BODY[HEADER]", format!("{HEAD}\r\n")))
            } else {
                None
            };
            let literal = body
                .map(|(key, data)| format!(" {key} {{{}}}\r\n{data}", data.len()))
                .unwrap_or_default();
            let uid = if folder == "Archive" { 43 } else { 42 };
            write(&mut socket,&format!("* 11 FETCH (UID {uid} FLAGS ({}) INTERNALDATE \"01-Jan-2026 12:00:00 +0000\"{structure}{literal})\r\n",flags.join(" "))).await;
        } else if cmd.starts_with("UID STORE ") {
            log.stores.push(cmd.to_string());
            let flag = cmd.split_once('(').unwrap().1.trim_end_matches(')');
            if flag == "refuse" {
                done = format!("{tag} NO secret-response-must-not-escape\r\n");
            } else if cmd.contains("+FLAGS") {
                flags.push(flag.into());
            } else {
                flags.retain(|v| v != flag);
            }
        } else if cmd.starts_with("UID MOVE ") {
            log.moves.push(cmd.to_owned());
            done = format!("{tag} OK [COPYUID 9 42 100] moved\r\n");
        } else if cmd.starts_with("UID EXPUNGE ") {
            log.deletes.push(cmd.to_string());
        } else if cmd.starts_with("APPEND ") {
            let length = cmd
                .rsplit_once('{')
                .unwrap()
                .1
                .trim_end_matches('}')
                .parse()
                .unwrap();
            assert!(
                cmd.starts_with("APPEND \"Gesendet\" (\\Seen)")
                    || cmd.starts_with("APPEND \"Drafts\" (\\Draft \\Seen)")
            );
            write(&mut socket, "+ ready\r\n").await;
            let mut data = vec![0; length];
            socket.read_exact(&mut data).await.unwrap();
            assert!(read(&mut socket).await.is_empty());
            log.append.push(data);
        } else if cmd == "LOGOUT" {
            write(&mut socket, &done).await;
            break;
        } else {
            assert!(cmd == "NOOP", "unexpected IMAP command");
        }
        write(&mut socket, &done).await;
    }
    log
}
