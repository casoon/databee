//! Made-up values of the kinds `fake` knows, derived from 32 bytes of digest. Pure and
//! deterministic: the same digest always gives the same value, and nothing here is random.
//! The masking of exports uses it; so can anything else that needs plausible test values.

use databee_model::FakeKind;

const FIRST: &[&str] = &[
    "Anna", "Ben", "Clara", "David", "Elena", "Felix", "Greta", "Hannes", "Ida", "Jonas", "Katja",
    "Lukas", "Marta", "Nils", "Olga", "Paul", "Quirin", "Rosa", "Stefan", "Tina", "Ulf", "Vera",
    "Walter", "Xenia", "Yusuf", "Zoe", "Alma", "Bruno", "Carla", "Dario", "Emil", "Frida",
    "Gustav", "Helga", "Ivan", "Julia", "Kurt", "Lena", "Moritz", "Nora", "Oskar", "Petra",
    "Rainer", "Sofia", "Theo", "Ursula", "Viktor", "Wanda", "Jan", "Mira",
];
const LAST: &[&str] = &[
    "Albrecht", "Becker", "Conrad", "Dietrich", "Engel", "Fischer", "Graf", "Hoffmann", "Iversen",
    "Jansen", "Koch", "Lang", "Meyer", "Neumann", "Ott", "Peters", "Quast", "Richter", "Schulz",
    "Thiel", "Uhlig", "Vogel", "Weber", "Xander", "Yilmaz", "Zimmer", "Arndt", "Brandt", "Claus",
    "Drescher", "Ebert", "Franke", "Gruber", "Haas", "Imhof", "Jung", "Keller", "Lorenz", "Maier",
    "Nowak", "Over", "Pohl", "Rausch", "Seidel", "Teske", "Unger", "Voss", "Wagner", "Ziegler",
    "Berg",
];
const STREET: &[&str] = &[
    "Hauptstrasse",
    "Bahnhofstrasse",
    "Gartenweg",
    "Lindenallee",
    "Schulstrasse",
    "Bergstrasse",
    "Dorfstrasse",
    "Kirchweg",
    "Waldstrasse",
    "Ringstrasse",
    "Muehlenweg",
    "Rosenstrasse",
    "Parkallee",
    "Birkenweg",
    "Feldstrasse",
    "Uferweg",
    "Marktplatz",
    "Gerberstrasse",
    "Wiesenweg",
    "Eichenallee",
];
const CITY: &[&str] = &[
    "Altstadt",
    "Neustadt",
    "Bergheim",
    "Seedorf",
    "Waldkirch",
    "Lindau",
    "Brunnen",
    "Hohenfeld",
    "Rosenau",
    "Talhausen",
    "Eichstetten",
    "Marktbreit",
    "Nordhafen",
    "Sonnenberg",
    "Wiesental",
    "Burgstadt",
    "Falkenau",
    "Gutach",
    "Hainburg",
    "Kirchberg",
    "Lauterbach",
    "Muehlheim",
    "Oberdorf",
    "Ravensberg",
    "Steinfurt",
    "Tannenberg",
    "Unterberg",
    "Vogelsang",
    "Wolfsburg",
    "Zellingen",
];
const DOMAIN: &[&str] = &["example.org", "example.com", "example.net"];
const WORD: &[&str] = &[
    "lorem",
    "ipsum",
    "dolor",
    "sit",
    "amet",
    "consectetur",
    "adipiscing",
    "elit",
    "sed",
    "do",
    "eiusmod",
    "tempor",
    "incididunt",
    "ut",
    "labore",
    "et",
    "dolore",
    "magna",
    "aliqua",
    "enim",
    "minim",
    "veniam",
    "quis",
    "nostrud",
    "exercitation",
    "ullamco",
    "laboris",
    "nisi",
    "aliquip",
    "commodo",
];

/// Reads numbers out of a digest, wrapping around when it runs out.
struct Bits<'a> {
    bytes: &'a [u8; 32],
    pos: usize,
}

impl Bits<'_> {
    fn below(&mut self, n: usize) -> usize {
        let a = self.bytes[self.pos % 32] as usize;
        let b = self.bytes[(self.pos + 1) % 32] as usize;
        self.pos += 2;
        ((a << 8) | b) % n
    }

    fn pick<'s>(&mut self, list: &[&'s str]) -> &'s str {
        list[self.below(list.len())]
    }

    fn digits(&mut self, n: usize) -> String {
        (0..n)
            .map(|_| char::from(b'0' + self.below(10) as u8))
            .collect()
    }
}

/// A value of `kind` from `digest`. The result is plain text without quotes or control
/// characters; `iban` has the shape of an IBAN with the check digits `00`, which no real
/// IBAN carries.
pub fn generate(kind: FakeKind, digest: &[u8; 32]) -> String {
    let mut b = Bits {
        bytes: digest,
        pos: 0,
    };
    match kind {
        FakeKind::FirstName => b.pick(FIRST).to_owned(),
        FakeKind::LastName => b.pick(LAST).to_owned(),
        FakeKind::Name => format!("{} {}", b.pick(FIRST), b.pick(LAST)),
        FakeKind::Email => {
            let (first, last) = (b.pick(FIRST), b.pick(LAST));
            let number = b.below(100);
            let domain = b.pick(DOMAIN);
            format!(
                "{}.{}{number}@{domain}",
                first.to_lowercase(),
                last.to_lowercase()
            )
        }
        FakeKind::Phone => format!("+49 1{} {}", b.digits(2), b.digits(7)),
        FakeKind::Street => {
            let street = b.pick(STREET);
            format!("{street} {}", b.below(199) + 1)
        }
        FakeKind::City => b.pick(CITY).to_owned(),
        FakeKind::Zip => b.digits(5),
        FakeKind::Iban => format!("DE00{}", b.digits(18)),
        FakeKind::Text => {
            let words: Vec<&str> = (0..6).map(|_| b.pick(WORD)).collect();
            let mut text = words.join(" ");
            if let Some(first) = text.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            text.push('.');
            text
        }
    }
}

/// The kind of value a column name suggests (`email`, `first_name`, `postcode` …), if any.
pub fn guess_kind(column: &str) -> Option<FakeKind> {
    let name = column.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| name.contains(n));
    let tokens: Vec<&str> = name.split(['_', '-', ' ']).collect();
    let token = |wanted: &[&str]| tokens.iter().any(|t| wanted.contains(t));
    if name.ends_with("_id") || name == "id" {
        return None;
    }
    Some(if has(&["email", "e_mail"]) {
        FakeKind::Email
    } else if has(&["iban"]) {
        FakeKind::Iban
    } else if has(&["phone", "mobile", "telefon", "fax"]) {
        FakeKind::Phone
    } else if has(&["firstname", "first_name", "given_name", "vorname"]) {
        FakeKind::FirstName
    } else if has(&[
        "lastname",
        "last_name",
        "surname",
        "family_name",
        "nachname",
    ]) {
        FakeKind::LastName
    } else if has(&["street", "strasse", "address_line"]) || token(&["address", "addr"]) {
        FakeKind::Street
    } else if has(&["zip", "postal", "postcode", "plz"]) {
        FakeKind::Zip
    } else if token(&["city", "town", "ort", "stadt"]) {
        FakeKind::City
    } else if token(&["name", "fullname"]) {
        FakeKind::Name
    } else if token(&[
        "comment",
        "note",
        "notes",
        "description",
        "bio",
        "text",
        "message",
    ]) {
        FakeKind::Text
    } else {
        return None;
    })
}

/// Whether a column name suggests personal data: `email`, `phone`, `iban`, `birth …`, `name`,
/// `address` and their relatives. A hint for a person to decide, never a decision.
pub fn looks_sensitive(column: &str) -> bool {
    let name = column.to_lowercase();
    if name.ends_with("_id") || name == "id" {
        return false;
    }
    if guess_kind(&name).is_some_and(|k| k != FakeKind::Text) {
        return true;
    }
    ["birth", "dob", "ssn", "passport", "tax_id", "salary"]
        .iter()
        .any(|n| name.contains(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(seed: u8) -> [u8; 32] {
        let mut d = [0u8; 32];
        for (i, b) in d.iter_mut().enumerate() {
            *b = seed.wrapping_mul(31).wrapping_add(i as u8 * 7);
        }
        d
    }

    #[test]
    fn values_are_deterministic_and_well_formed() {
        for seed in 0..20 {
            let d = digest(seed);
            let kinds = [
                FakeKind::Email,
                FakeKind::Name,
                FakeKind::FirstName,
                FakeKind::LastName,
                FakeKind::Phone,
                FakeKind::Street,
                FakeKind::City,
                FakeKind::Zip,
                FakeKind::Iban,
                FakeKind::Text,
            ];
            for kind in kinds {
                let v = generate(kind, &d);
                assert_eq!(v, generate(kind, &d));
                assert!(
                    !v.is_empty() && !v.contains(['\'', '"', '\\', '\n', '\t']),
                    "{v}"
                );
            }
            assert_eq!(generate(FakeKind::Zip, &d).len(), 5);
            let iban = generate(FakeKind::Iban, &d);
            assert!(iban.starts_with("DE00") && iban.len() == 22, "{iban}");
            let email = generate(FakeKind::Email, &d);
            assert!(email.contains('@') && email.is_ascii(), "{email}");
        }
    }

    #[test]
    fn names_hint_at_kinds() {
        assert_eq!(guess_kind("email"), Some(FakeKind::Email));
        assert_eq!(guess_kind("billing_phone"), Some(FakeKind::Phone));
        assert_eq!(guess_kind("first_name"), Some(FakeKind::FirstName));
        assert_eq!(guess_kind("name"), Some(FakeKind::Name));
        assert_eq!(guess_kind("customer_id"), None);
        assert!(looks_sensitive("birth_date"));
        assert!(looks_sensitive("street_address"));
        assert!(!looks_sensitive("status"));
        assert!(!looks_sensitive("address_id"));
    }
}
