# Charset detection: tables and method

`measure.py` writes `crates/otworz-text/src/charset/languages.rs` (ADR-0020) from texts in
each language. How to run it, and where the texts came from, is in the script.

How the quality was measured: the other half of the texts, cut into pieces of 30, 100, 400
and 3,000 characters, encoded in each charset of the language's family, and compared after
decoding with the detected charset. The results are in ADR-0020. The detector was also run on
about 198,000 files of a Mac that are not UTF-8: it answered for 114 of them. Looking through
the list, the ordinary text files in an encoding that Otworz offers were right. Wrong were
artificial test data, and a few locale files in encodings that are not offered, such as
ISO-8859-4, which got the most similar one.
