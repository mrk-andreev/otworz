"""Measures languages.rs (ADR-0020) and prints it.

Usage: python3 -I measure.py DIR > crates/otworz-text/src/charset/languages.rs
DIR has one LANGUAGE.json for each language below: a list of texts in that language.
The files were not kept. They were random introductions from Wikipedia of 2026-12-14, and
for the other languages the interface texts of macOS 27. Half of each was kept for testing.
"""
import collections, json, math, os, sys

FAMILIES = {
    "Western": "en de fr es pt it nl sv da no fi is ca et".split(),
    "CentralEuropean": "pl cs sk hu ro hr sl".split(),
    "Cyrillic": "ru uk bg be sr mk".split(),
    "Greek": ["el"], "Turkish": ["tr"], "Baltic": ["lt", "lv", "et"], "Hebrew": ["he"],
}
CODECS = {
    "Western": "cp1252 iso8859-15 mac_roman cp437", "CentralEuropean": "cp1250 iso8859-2",
    "Cyrillic": "cp1251 koi8-r koi8-u cp866", "Greek": "cp1253", "Turkish": "cp1254",
    "Baltic": "cp1257", "Hebrew": "cp1255",
}
SYMBOLS = set("’“”–—…«» ©°‘„•€®§£·™№½²´¿¡")
# These charsets are older than the comma below.
OLD = str.maketrans("șțȘȚ", "şţŞŢ")


def is_letter(c):
    return c.isalpha() and c not in "ªº"


def measure(texts, codecs):
    known = {bytes([b]).decode(c, "ignore") for c in codecs for b in range(128, 256)}
    count, before, after = (collections.Counter() for _ in range(3))
    ascii_before, ascii_after = collections.Counter(), collections.Counter()
    symbols = 0
    for text in texts:
        text = "\n" + text.translate(OLD).replace("́", "") + "\n"
        for a, c, b in zip(text, text[1:], text[2:]):
            if ord(c) < 128:
                continue
            if not is_letter(c):
                symbols += c in SYMBOLS
                continue
            c = c.lower()
            if c not in known:
                continue
            count[c] += 1
            before[c] += is_letter(a)
            after[c] += is_letter(b)
            if is_letter(a) and ord(a) < 128:
                ascii_before[a.lower()] += 1
            if is_letter(b) and ord(b) < 128:
                ascii_after[b.lower()] += 1
    total = sum(count.values())
    letters = [
        (c, round(n / total * 1e4), round((before[c] + 1) / (n + 2) * 100), round((after[c] + 1) / (n + 2) * 100))
        for c, n in count.most_common() if n / total >= 0.0005
    ]

    def weights(near):
        all = sum(near.values()) + 26
        return [max(-127, min(127, round(32 * math.log(26 * (near[c] + 1) / all)))) for c in "abcdefghijklmnopqrstuvwxyz"]

    share = symbols / (symbols + total)
    return letters, share, weights(ascii_before), weights(ascii_after)


def main(directory):
    print("//! How letters are used in each language, for [`detect`](super::detect).")
    print("//!")
    print("//! Written by `spikes/charset-detection/measure.py`.\n")
    print("use super::detect::{Family, Language, Letter as L};\n")
    print("#[rustfmt::skip]\npub(super) static LANGUAGES: &[Language] = &[")
    for family, languages in FAMILIES.items():
        latin = family in ("Western", "CentralEuropean", "Turkish", "Baltic")
        for language in languages:
            if not os.path.exists(os.path.join(directory, language + ".json")):
                print("missing:", language, file=sys.stderr)
                continue
            with open(os.path.join(directory, language + ".json")) as f:
                letters, share, before, after = measure(json.load(f), CODECS[family].split())
            # Nearly all of them are quotes in English.
            symbols = 80 if language == "en" else round(100 * min(0.8, max(0.12, share)))
            print(f"    // {language}")
            print(f"    Language {{ family: Family::{family}, symbols: {symbols}, letters: &[")
            row = [f"L('{c}', {n}, {b}, {a})," for c, n, b, a in letters]
            for i in range(0, len(row), 5):
                print("        " + " ".join(row[i:i + 5]))
            print("    ],")
            for name, values in ("before", before), ("after", after):
                print(f"        {name}: &[{', '.join(map(str, values)) if latin else ''}],")
            print("    },")
    print("];")


main(sys.argv[1])
