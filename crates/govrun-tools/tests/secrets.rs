use govrun_tools::secrets::redact;

// All values below are fake and shaped only to match the patterns.
#[test]
fn each_pattern_is_redacted() {
    let cases = [
        (
            "key sk-ant-api03-FAKEfakeFAKEfake123 end",
            "[redacted:anthropic]",
        ),
        ("sk-FAKEfakeFAKEfakeFAKEfake1234", "[redacted:openai]"),
        ("aws AKIAABCDEFGHIJKLMNOP", "[redacted:aws]"),
        ("ghp_FAKEfakeFAKEfakeFAKEfake1234", "[redacted:github]"),
        ("github_pat_FAKE_fakeFAKEfakeFAKE1234", "[redacted:github]"),
        ("xoxb-1234-FAKEfakeFAKE", "[redacted:slack]"),
        (
            "Authorization: Bearer abc.def.FAKE123",
            "Bearer [redacted:bearer]",
        ),
        (
            "DB_PASSWORD=hunter2hunter2",
            "DB_PASSWORD=[redacted:assignment]",
        ),
        (
            "export MY_TOKEN=\"fake-token-value\"",
            "MY_TOKEN=\"[redacted:assignment]\"",
        ),
    ];
    for (input, want) in cases {
        let (out, n) = redact(input);
        assert!(out.contains(want), "{input} -> {out}");
        assert_eq!(n, 1, "{input} -> {out}");
    }
}

#[test]
fn private_key_block_is_one_redaction() {
    let text = "before\n-----BEGIN RSA PRIVATE KEY-----\nFAKEFAKE\nFAKEFAKE\n-----END RSA PRIVATE KEY-----\nafter";
    let (out, n) = redact(text);
    assert_eq!(out, "before\n[redacted:private-key]\nafter");
    assert_eq!(n, 1);
}

#[test]
fn counts_add_up_and_specific_kinds_win() {
    let (out, n) =
        redact("OPENAI_API_KEY=sk-FAKEfakeFAKEfakeFAKEfake1234 and AKIAABCDEFGHIJKLMNOP");
    assert_eq!(n, 2);
    assert!(out.contains("OPENAI_API_KEY=[redacted:openai]"));
}

#[test]
fn no_false_positives() {
    for text in [
        "task-1 is done",
        "risk-free desk-top",
        "let key = value;",
        "tokens: 1200",
        "the password field is empty",
        "KEY=[redacted:aws]",
    ] {
        let (out, n) = redact(text);
        assert_eq!(n, 0, "{text} -> {out}");
        assert_eq!(out, text);
    }
}

#[test]
fn ordinary_code_assignments_are_left_alone() {
    for text in [
        "key=lambda x: x[0]",
        "sort_key=name",
        "tokens=tokenizer(x)",
        "monkey=banana",
        "cache_key=user_id",
        "api_key=short",
        "MAX_TOKENS=4096",
        "MAX_TOKENS=40960000",
        "CACHE_KEY=1.2.3",
    ] {
        let (out, n) = redact(text);
        assert_eq!(n, 0, "{text} -> {out}");
    }
}

#[test]
fn upper_case_or_generated_values_are_redacted() {
    let (out, n) = redact("API_KEY=abcd1234efgh5678");
    assert_eq!((out.as_str(), n), ("API_KEY=[redacted:assignment]", 1));
    let (out, n) = redact("api_key=abcd1234efgh5678ijkl");
    assert_eq!((out.as_str(), n), ("api_key=[redacted:assignment]", 1));
}

#[test]
fn cut_off_private_key_is_redacted_to_the_end() {
    let text = "log line\n-----BEGIN OPENSSH PRIVATE KEY-----\nFAKEFAKEFAKE\nFAKEFA";
    let (out, n) = redact(text);
    assert_eq!(out, "log line\n[redacted:private-key]");
    assert_eq!(n, 1);
}

// Formats the hunt found unredacted. All values are fake.
#[test]
fn spaced_json_yaml_url_google_and_stripe_forms_are_redacted() {
    let cases = [
        (
            "aws_secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "aws_secret_access_key = [redacted:assignment]",
        ),
        (
            "AWS_SECRET_ACCESS_KEY = wJalrXUtnFEMIK7MDENG",
            "AWS_SECRET_ACCESS_KEY = [redacted:assignment]",
        ),
        (
            "API_TOKEN: abcdefgh12345",
            "API_TOKEN: [redacted:assignment]",
        ),
        (
            r#"{"api_key": "fakeFAKE12"}"#,
            r#"{"api_key": "[redacted:key-name]"}"#,
        ),
        (
            r#"{"password":"correcthorse"}"#,
            r#"{"password":"[redacted:key-name]"}"#,
        ),
        ("password: hunter2hunter2", "password: [redacted:key-name]"),
        ("  secret: s3cr3t-value", "  secret: [redacted:key-name]"),
        ("token: 'abc123def456'", "token: '[redacted:key-name]'"),
        ("passwd = 'pa55word!'", "passwd = '[redacted:key-name]'"),
        (
            "client_secret: Zm9vYmFy-czNjcjN0",
            "client_secret: [redacted:assignment]",
        ),
        (
            r#""private_key": "MIIEvQIBADANBgkqhkiG9w0BAQEFAASC""#,
            r#""private_key": "[redacted:assignment]""#,
        ),
        (
            "postgres://admin:hunter2@db.internal:5432/app",
            "postgres://admin:[redacted:url-password]@db.internal:5432/app",
        ),
        (
            "redis://:s3cret@cache:6379",
            "redis://:[redacted:url-password]@cache:6379",
        ),
        (
            "key=AIzaSyFAKEfakeFAKEfakeFAKEfakeFAKEfake1",
            "key=[redacted:google]",
        ),
        ("sk_live_FAKEfakeFAKE1234", "[redacted:stripe]"),
        ("rk_live_FAKEfakeFAKE1234", "[redacted:stripe]"),
        ("sk_test_FAKEfakeFAKE1234", "[redacted:stripe]"),
    ];
    for (input, want) in cases {
        let (out, n) = redact(input);
        assert_eq!(out, want, "{input}");
        assert_eq!(n, 1, "{input} -> {out}");
    }
}

#[test]
fn prose_and_code_around_secret_names_are_not_mangled() {
    for text in [
        "the password field is empty",
        "Reset your password: see the wiki page for steps",
        "Enter the password when asked, then press return.",
        "password: string,",
        "secret: SecretString,",
        "client_secret: ClientSecret,",
        "token: Option<String>,",
        "password = get_password()",
        "secret = self.secret",
        r#"{"token": 12345678}"#,
        "tokens: 1200",
        "https://example.com:8080/path@x",
        "http://user@host/path",
        "git@github.com:org/repo.git",
    ] {
        let (out, n) = redact(text);
        assert_eq!((out.as_str(), n), (text, 0), "{text}");
    }
    // In prose only the value goes.
    let (out, n) = redact("The admin password: hunter2hunter2 was rotated today.");
    assert_eq!(
        (out.as_str(), n),
        (
            "The admin password: [redacted:key-name] was rotated today.",
            1
        )
    );
}

#[test]
fn redaction_stays_linear_on_large_input() {
    let line = "password: x token = y https://u@h/ AIza sk_live_ api_key: \"z\"\n";
    let text = line.repeat(20 * 1024 * 1024 / line.len());
    let t = std::time::Instant::now();
    let _ = redact(&text);
    assert!(
        t.elapsed() < std::time::Duration::from_secs(20),
        "{:?}",
        t.elapsed()
    );
}

#[test]
fn a_bare_key_name_is_not_a_secret_name() {
    for text in [
        "cache_key: build-cache-v1-linux",
        "sort_key = abcdefgh12345678xyz",
        "key: abcdefgh12345678xyz",
        "primary_key: user_id_2024_v1",
    ] {
        let (out, n) = redact(text);
        assert_eq!((out.as_str(), n), (text, 0), "{text}");
    }
    for text in [
        "auth_key: abcdefgh12345678xyz",
        "github_token = abcdefgh12345678xyz",
        "apikey: abcdefgh12345678xyz",
        "db_secret: abcdefgh12345678xyz",
    ] {
        let (_, n) = redact(text);
        assert_eq!(n, 1, "{text}");
    }
}

#[test]
fn a_huge_value_after_a_secret_name_is_fast() {
    let text = format!("x_token: {}", "a".repeat(5 * 1024 * 1024));
    // The quadratic shape this guards against took minutes; the best of
    // three runs keeps a loaded machine from failing a linear one.
    let took = (0..3)
        .map(|_| {
            let t = std::time::Instant::now();
            let _ = redact(&text);
            t.elapsed()
        })
        .min()
        .unwrap();
    let limit = if cfg!(debug_assertions) {
        10_000
    } else {
        1_000
    };
    assert!(took.as_millis() < limit, "{took:?}");
    // A normal value is redacted as before.
    let (out, n) = redact("x_token: abcd1234efgh5678");
    assert_eq!((out.as_str(), n), ("x_token: [redacted:assignment]", 1));
}

#[test]
fn a_value_longer_than_the_read_window_is_redacted_to_its_end() {
    let secret = "A1b2C3d4".repeat(2_500); // 20 KB under a secret's name
    for text in [
        format!("{{\"api_key\": \"{secret}\"}}"),
        format!("api_key: {secret}"),
        format!("OPENAI_API_KEY={secret}"),
    ] {
        let (out, n) = redact(&text);
        assert!(n >= 1, "nothing was redacted: {text:.40}");
        assert!(
            out.len() < 200,
            "a tail of {} bytes is left in the clear",
            out.len()
        );
    }
}

/// Passwords and tokens written on a command line (a command shown on the
/// phone, in a receipt or in an ask) are redacted; options that only look
/// alike are not.
#[test]
fn command_line_credentials_are_redacted() {
    for (text, secret) in [
        ("curl -u admin:hunter2 https://x.example", "hunter2"),
        ("curl -uadmin:hunter2 https://x.example", "hunter2"),
        ("curl --user=admin:hunter2 https://x.example", "hunter2"),
        ("wget --user admin:hunter2 https://x.example", "hunter2"),
        ("mysql -psupersecret123 -h db", "supersecret123"),
        ("mysqldump -u root -psupersecret123 shop", "supersecret123"),
        ("tool --password hunter22", "hunter22"),
        ("tool --password=hunter22", "hunter22"),
        ("tool --passwd 'hunter22'", "hunter22"),
        ("gh --token fakeTOKEN123 api", "fakeTOKEN123"),
        ("cli --api-key=fakeKEY123 run", "fakeKEY123"),
        (
            "git clone https://fakeTOKENfake1234567890abcd@github.com/o/r",
            "fakeTOKENfake1234567890abcd",
        ),
        (
            "curl -H \"Authorization: Basic YWRtaW46aHVudGVyMg==\" https://x.example",
            "YWRtaW46aHVudGVyMg==",
        ),
    ] {
        let (out, n) = redact(text);
        assert!(n >= 1 && !out.contains(secret), "{text} -> {out}");
    }
    // The bearer form keeps its own kind.
    let (out, n) = redact("curl -H 'Authorization: Bearer abc.def.FAKE123' x");
    assert_eq!(
        (out.as_str(), n),
        ("curl -H 'Authorization: Bearer [redacted:bearer]' x", 1)
    );
}

#[test]
fn options_that_look_like_credentials_are_left() {
    for text in [
        "ls -p",
        "tar -pxf a.tar",
        "ssh -p 22 host",
        "docker run -p 8080:80 img",
        "docker run -u 1000:1000 img",
        "grep -u x file",
        "mysql -p 8080",
        "mysql -p80",
        "tool --password --verbose",
        "cmd --token-file ./t.txt",
        "git clone git@github.com:o/r.git",
        "ssh user@host",
        "open https://user@example.com/x",
        "mysql -p shop",
    ] {
        let (out, n) = redact(text);
        assert_eq!((out.as_str(), n), (text, 0), "{text}");
    }
}
