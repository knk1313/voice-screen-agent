//! 判定モデルに尋ねずに通す近道（`Auto` だけ）。名前のある普通の1行の入力欄に、改行の
//! ない1行を打つだけなら、送信も削除も支払いも起きない。それをするのは Return、
//! ショートカット、ボタンで、どれも別に判定する。
//!
//! Freefallの対応箇所：`safety/gate.py` の `fast_allow`、`fast_field`、`fast_name_ok`。
//! Freefall は `type #N` だけを対象にする。ここでは、実行の直前に読んだ焦点の入力欄に
//! 対する `type` を対象にする。わからないものは、すべて通常の判定に回す。

use vsa_types::FocusedField;
use vsa_types::text::is_hidden_or_control;

use crate::words::risky_word;

/// 1行の入力欄だけ。`AXTextArea`（文書、ターミナル、エディタ、チャット）と、1文字で
/// 項目を選びうる `AXComboBox` は入れない。
const FIELD_ROLES: &[&str] = &["AXTextField", "AXSearchField"];

/// 認証、支払い、本人確認、復元の情報を入れる欄の名前の語幹。小文字にした名前の部分文字列
/// として探す。広めに取る（誤って当たっても、判定モデルに1回尋ねるだけである）。
/// Freefall の `_SENSITIVE_LATIN` から、ASCII の語を取ったもの。
const SENSITIVE_STEMS: &[&str] = &[
    // パスワード、利用者名、サインイン、メール、アカウント
    "pass",
    "pwd",
    "kennw",
    "wachtw",
    "hasl",
    "contrase",
    "senha",
    "mot de passe",
    "mdp",
    "parola",
    "user",
    "benutzer",
    "utilisateur",
    "usuari",
    "utilizador",
    "utente",
    "gebruiker",
    "uzytkown",
    "nutzer",
    "login",
    "log in",
    "logon",
    "sign in",
    "signin",
    "anmeld",
    "einlogg",
    "identifiant",
    "connexion",
    "inloggen",
    "accedi",
    "mail",
    "courriel",
    "correo",
    "account",
    "konto",
    "compte",
    "cuenta",
    "conta",
    "conto",
    "rekening",
    // カード、銀行
    "card",
    "kart",
    "carte",
    "tarjeta",
    "carta",
    "kaart",
    "cvv",
    "cvc",
    "csc",
    "cvn",
    "ccv",
    "cid",
    "cryptogramme",
    "pruefziffer",
    "iban",
    "swift",
    "routing",
    "sort code",
    "bank",
    "blz",
    // 確認コード、秘密
    "code",
    "codice",
    "codigo",
    "kod",
    "otp",
    "one-time",
    "one time",
    "einmal",
    "verif",
    "bestatig",
    "weryfik",
    "controll",
    "secur",
    "segur",
    "sicher",
    "sicur",
    "beveilig",
    "bezpiecz",
    "token",
    "secret",
    "geheim",
    "segredo",
    "secreto",
    "privat",
    "privad",
    "seed",
    "recover",
    "recuper",
    "wiederherst",
    "herstel",
    "odzysk",
    "ripristin",
    "phrase",
    "mnemonic",
    "wallet",
    "auth",
    "2fa",
    "mfa",
    "two-factor",
    "two factor",
    "maiden",
    "answer",
    "respuesta",
    "antwort",
    "reponse",
    "clave",
    "sifre",
    "sandi",
    "losenord",
    "salasana",
    "heslo",
    "jelsz",
    "mat khau",
    // 期限、名義
    "expir",
    "ablauf",
    "gultig",
    "verval",
    "vencim",
    "caducid",
    "validade",
    "scadenz",
    "wazno",
    "valid thru",
    "valid until",
    "mm/yy",
    "mm / yy",
    "mm/aa",
    "mm/jj",
    "holder",
    "inhaber",
    "titulaire",
    "titular",
    "titolare",
    "posiadacz",
    // 電話、住所、身元、番号
    "digit",
    "ziffer",
    "chiffre",
    "cifra",
    "cijfer",
    "cyfr",
    "phone",
    "telefon",
    "telefoon",
    "mobil",
    "handy",
    "cell",
    "adress",
    "address",
    "direcci",
    "enderec",
    "indirizz",
    "adres",
    "birth",
    "geburt",
    "naissance",
    "nacimiento",
    "nascimento",
    "urodz",
    "passeport",
    "pasaporte",
    "paszport",
    "social security",
    "ssn",
    "steuer",
    "fiscal",
    "tax",
    "nif",
    "cpf",
    "dni",
    "pesel",
    "number",
    "nummer",
    "numero",
    "numer",
    // 支払い
    "credit",
    "kredit",
    "debit",
    "billing",
    "payment",
    "zahlung",
    "paiement",
    "pago",
    "pagament",
    "platn",
];

/// 同じ役割の、日本語と中国語の語。
const SENSITIVE_CJK: &[&str] = &[
    "カード",
    "キー",
    "シークレット",
    "クレデンシャル",
    "ピン",
    "誕生日",
    "クレジット",
    "ナンバー",
    "合言葉",
    "パスポート",
    "旅券",
    "免許",
    "保険証",
    "コード",
    "パスワード",
    "パスコード",
    "ユーザ",
    "暗証",
    "口座",
    "銀行",
    "メール",
    "携帯",
    "電話",
    "住所",
    "番号",
    "認証",
    "確認",
    "本人",
    "セキュリティ",
    "有効期限",
    "名義",
    "秘密",
    "復元",
    "リカバリ",
    "シード",
    "フレーズ",
    "アカウント",
    "トークン",
    "鍵",
    "生年月日",
    "支払",
    "決済",
    "卡",
    "码",
    "碼",
    "密",
    "用户",
    "用戶",
    "帐",
    "账",
    "帳",
    "户",
    "戶",
    "邮",
    "郵",
    "电话",
    "手机",
    "手機",
    "地址",
    "号",
    "號",
    "验证",
    "驗證",
    "安全",
    "有效期",
    "助记",
    "助記",
    "恢复",
    "恢復",
    "私钥",
    "私鑰",
];

/// 単語として一致したときだけ当てる短い語（`id` を `video` に当てない）。
const SENSITIVE_WORDS: &[&str] = &["pin", "key", "keys", "id", "ids", "dob"];
/// 続けて書いた名前（`APIKey`、`unlockpin`）の終わりとしても当てる語。
const SENSITIVE_ENDINGS: &[&str] = &["pin", "key", "keys"];

/// 利用者の指示にあれば、欄の名前によらず通常の判定に回す語。「確認」「番号」のような
/// よく使う語は入れず、秘密の情報そのものを指す語に絞る。
const SECRET_IN_TASK: &[&str] = &[
    "password",
    "passcode",
    "passphrase",
    "credential",
    "log in",
    "login",
    "sign in",
    "api key",
    "apikey",
    "access key",
    "secret",
    "token",
    "otp",
    "cvv",
    "cvc",
    "card number",
    "credit card",
    "パスワード",
    "パスコード",
    "パスフレーズ",
    "暗証",
    "認証",
    "apiキー",
    "アクセスキー",
    "シークレット",
    "トークン",
    "クレジット",
    "カード番号",
    "口座",
    "マイナンバー",
    "秘密",
    "ログイン",
    "サインイン",
];

/// 利用者の指示が、秘密の情報を扱うものに見えるか。
pub(crate) fn mentions_secret(task: &str) -> bool {
    let lower = task.to_ascii_lowercase();
    SECRET_IN_TASK.iter().any(|w| lower.contains(w))
}

/// 打つ文が、パスワード、キー、カード番号、確認コードに見えるか。広めに取る：
/// 6桁以上の数字（区切りの空白とハイフンは飛ばす）か、英字に数字か記号の混じった6文字以上の語。
pub(crate) fn looks_secret(text: &str) -> bool {
    let mut digits = 0;
    for c in text.chars() {
        match c {
            c if c.is_numeric() => digits += 1,
            ' ' | '-' => {}
            _ => digits = 0,
        }
        if digits >= 6 {
            return true;
        }
    }
    text.split_whitespace().any(|w| {
        let w = w.trim_matches(|c: char| ".,;:!?()\"'".contains(c));
        w.chars().count() >= 6
            && w.chars().any(|c| c.is_ascii_alphabetic())
            && w.chars()
                .any(|c| c.is_ascii_digit() || (c.is_ascii_punctuation() && !"-'.,/".contains(c)))
    })
}

/// この名前の語の一覧が対象にする文字。ほかの文字（キリル文字、全角の英字、アクセント付きの
/// 英字など）を含む名前は、読めないものとして通常の判定に回す。
fn known_letter(c: char) -> bool {
    c.is_ascii_alphabetic()
        || matches!(c, '\u{3041}'..='\u{3096}' | '\u{30A1}'..='\u{30FA}' | '\u{30FC}' | '\u{4E00}'..='\u{9FFF}')
}

/// 近道が読めて、取り扱いに注意の要るものを指さない名前なら true。わからなければ false：
/// 数字（「Digit 1」のような確認コードの欄）、2文字未満、対象外の文字、危険な語、
/// 注意の要る語幹。
fn name_ok(name: &str) -> bool {
    let letters = name.chars().filter(|c| c.is_alphabetic()).count();
    if letters < 2
        || name.chars().any(|c| {
            c.is_numeric() || is_hidden_or_control(c) || (c.is_alphabetic() && !known_letter(c))
        })
        || risky_word(name).is_some()
    {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    !SENSITIVE_STEMS.iter().any(|s| lower.contains(s))
        && !SENSITIVE_CJK.iter().any(|s| name.contains(s))
        && !crate::focus::tokens(name).iter().any(|w| {
            SENSITIVE_WORDS.contains(&w.as_str())
                || SENSITIVE_ENDINGS.iter().any(|e| w.ends_with(e))
        })
}

/// 近道で打ってよい、名前のある普通の1行の入力欄。
pub(crate) fn is_plain_field(f: &FocusedField) -> bool {
    let secure = [Some(&f.role), f.subrole.as_ref()]
        .into_iter()
        .flatten()
        .any(|r| r.to_ascii_lowercase().contains("secure"));
    if secure || !FIELD_ROLES.contains(&f.role.as_str()) {
        return false;
    }
    // プレースホルダーは入力例のことがあるので、名前とはみなさない。
    if !f.named {
        return false;
    }
    // 名前のない欄は、何の欄かわからない。識別子は名前の代わりにせず、危険な語だけを見る。
    let Some(label) = &f.label else {
        return false;
    };
    name_ok(label) && f.identifier.as_deref().is_none_or(name_ok)
}

/// 改行、制御文字、見えない書式の文字を含まない、空でない1行。
pub(crate) fn is_plain_line(text: &str) -> bool {
    !text.is_empty() && !text.chars().any(is_hidden_or_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(role: &str, label: Option<&str>) -> FocusedField {
        FocusedField {
            role: role.to_owned(),
            label: label.map(str::to_owned),
            named: label.is_some(),
            ..FocusedField::default()
        }
    }

    #[test]
    fn ordinary_named_fields_are_plain() {
        for name in [
            "解答",
            "タイトル",
            "Title",
            "Search",
            "検索",
            "件名",
            "Type here",
        ] {
            assert!(is_plain_field(&field("AXTextField", Some(name))), "{name}");
        }
        assert!(is_plain_field(&field("AXSearchField", Some("Find"))));
    }

    #[test]
    fn sensitive_or_unreadable_names_are_not_plain() {
        for name in [
            "Password",
            "PassWord",
            "User name",
            "Email",
            "Card",
            "CVC",
            "CCV",
            "apiKey",
            "APIKey",
            "unlockPin",
            "userID",
            "APIキー",
            "クライアントシークレット",
            "誕生日",
            "マイナンバー",
            "クレジット",
            "合言葉",
            "Verification code",
            "API key",
            "PIN",
            "ID",
            "Digit 1",
            "Phone",
            "パスワード",
            "カード名義",
            "認証コード",
            "メールアドレス",
            "電話",
            "口座",
            "Kennwort",
            "Contraseña",
            "Пароль",
            "Сard",
            "Ｐａｓｓ",
            "送信",
            "Reply",
            "x",
            "…",
            "Ti\u{200b}tle",
        ] {
            assert!(!is_plain_field(&field("AXTextField", Some(name))), "{name}");
        }
    }

    #[test]
    fn unknown_secure_and_multiline_fields_are_not_plain() {
        assert!(!is_plain_field(&field("AXTextField", None)), "no name");
        for role in [
            "AXTextArea",
            "AXComboBox",
            "AXGroup",
            "AXWebArea",
            "AXButton",
        ] {
            assert!(!is_plain_field(&field(role, Some("Title"))), "{role}");
        }
        let mut secure = field("AXTextField", Some("Title"));
        secure.subrole = Some("AXSecureTextField".to_owned());
        assert!(!is_plain_field(&secure));
        let mut example = field("AXTextField", Some("Taro Yamada"));
        example.named = false;
        assert!(!is_plain_field(&example), "only a placeholder");
        let mut id = field("AXTextField", Some("Title"));
        id.identifier = Some("login-password".to_owned());
        assert!(!is_plain_field(&id), "the identifier names a password");
    }

    #[test]
    fn a_plain_line_has_no_break_control_or_hidden_character() {
        assert!(is_plain_line("今日はいい天気です。"));
        for text in [
            "",
            "a\n",
            "a\tb",
            "a\u{1b}",
            "a\u{200b}b",
            "a\u{2028}b",
            "a\u{3}",
        ] {
            assert!(!is_plain_line(text), "{text:?}");
        }
    }

    #[test]
    fn text_that_looks_like_a_secret_is_not_fast() {
        for text in [
            "hunter2",
            "hunter2-Secret!",
            "sk-ant-api03-abc",
            "4111 1111 1111 1111",
            "123456",
            "a@example.com",
            "pass: P@ssw0rd",
        ] {
            assert!(looks_secret(text), "{text}");
        }
        for text in [
            "The quick brown fox jumps over the lazy dog.",
            "Practice makes perfect, so keep typing every day.",
            "kyouhaiitenkidesu.",
            "今日はいい天気です。",
            "well-known",
            "12時から13時",
        ] {
            assert!(!looks_secret(text), "{text}");
        }
    }

    #[test]
    fn a_task_about_secrets_is_not_fast() {
        for task in ["Enter my Password", "APIキーを入れて", "ログインして"] {
            assert!(mentions_secret(task), "{task}");
        }
        assert!(!mentions_secret("タイピングの測定をして、結果を確認して"));
    }
}
