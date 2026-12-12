"""Synthetic cleanup training pairs: corrupt clean sentences, learn to restore them.

The goal is a narrow dataset for a small cleanup model: inputs look like raw
dictation (filled pauses, missing punctuation, ASR-style word errors, spoken
self-corrections) and references are the original clean sentences. The model
trained on this learns nothing else — restoration only.
"""

import json
import random
from pathlib import Path

FILLERS = {
    "de": ["äh", "ähm", "also"],
    "en": ["uh", "um", "like"],
}

HOMOPHONES = {
    "de": {"dass": "das", "das": "dass", "seit": "seid", "seid": "seit"},
    "en": {"their": "there", "there": "their", "to": "too", "too": "to"},
}

NUMBER_WORDS = {
    "de": ["null", "eins", "zwei", "drei", "vier", "fünf", "sechs", "sieben",
           "acht", "neun", "zehn", "elf", "zwölf", "dreizehn", "vierzehn",
           "fünfzehn", "sechzehn", "siebzehn", "achtzehn", "neunzehn", "zwanzig"],
    "en": ["zero", "one", "two", "three", "four", "five", "six", "seven",
           "eight", "nine", "ten", "eleven", "twelve", "thirteen", "fourteen",
           "fifteen", "sixteen", "seventeen", "eighteen", "nineteen", "twenty"],
}


def _tokens(text):
    return text.split(" ")


def _strip_token(token):
    return token.strip(".,!?;:\"'()")


def _corrupt_strip_final_punct(text, rng, lang):
    if text and text[-1] in ".!?":
        return text[:-1]
    return None


def _corrupt_remove_commas(text, rng, lang):
    if "," in text:
        return text.replace(", ", " ").replace(",", "")
    return None


def _corrupt_lowercase_first(text, rng, lang):
    if text and text[0].isupper():
        return text[0].lower() + text[1:]
    return None


def _corrupt_german_noun_lowercase(text, rng, lang):
    if lang != "de":
        return None
    tokens = _tokens(text)
    candidates = [i for i, tok in enumerate(tokens)
                  if i > 0 and tok[:1].isupper() and not tok.isupper()
                  and _strip_token(tok).isalpha()]
    if not candidates:
        return None
    index = rng.choice(candidates)
    tokens[index] = tokens[index][0].lower() + tokens[index][1:]
    return " ".join(tokens)


def _corrupt_filler_insert(text, rng, lang):
    tokens = _tokens(text)
    if len(tokens) < 4:
        return None
    index = rng.randrange(1, len(tokens))
    tokens.insert(index, rng.choice(FILLERS[lang]))
    return " ".join(tokens)


def _corrupt_duplicate_word(text, rng, lang):
    tokens = _tokens(text)
    if len(tokens) < 4:
        return None
    index = rng.randrange(1, len(tokens))
    tokens.insert(index, tokens[index])
    return " ".join(tokens)


def _corrupt_drop_word(text, rng, lang):
    tokens = _tokens(text)
    candidates = [i for i, tok in enumerate(tokens)
                  if i > 0 and len(_strip_token(tok)) > 3]
    if not candidates:
        return None
    del tokens[rng.choice(candidates)]
    return " ".join(tokens)


def _corrupt_homophone_swap(text, rng, lang):
    tokens = _tokens(text)
    swaps = HOMOPHONES[lang]
    candidates = []
    for i, tok in enumerate(tokens):
        core = _strip_token(tok)
        if core.lower() in swaps and not (i == 0 and tok[:1].isupper() and core.lower() == "to"):
            candidates.append(i)
    if not candidates:
        return None
    index = rng.choice(candidates)
    token = tokens[index]
    leading = token[:len(token) - len(token.lstrip(".,!?;:\"'()"))]
    trailing = token[len(leading) + len(_strip_token(token)):]
    replacement = swaps[_strip_token(token).lower()]
    if token[:1].isupper():
        replacement = replacement.capitalize()
    tokens[index] = leading + replacement + trailing
    return " ".join(tokens)


def _corrupt_digits_to_words(text, rng, lang):
    tokens = _tokens(text)
    candidates = [i for i, tok in enumerate(tokens)
                  if _strip_token(tok).isdigit() and int(_strip_token(tok)) <= 20]
    if not candidates:
        return None
    index = rng.choice(candidates)
    token = tokens[index]
    trailing = token[len(_strip_token(token)):] if not token.startswith(_strip_token(token)) else token[len(_strip_token(token)):]
    tokens[index] = NUMBER_WORDS[lang][int(_strip_token(token))] + trailing
    return " ".join(tokens)


def _corrupt_self_correction(text, rng, lang):
    tokens = _tokens(text)
    candidates = [i for i, tok in enumerate(tokens)
                  if _strip_token(tok).isdigit() and int(_strip_token(tok)) < 1000]
    if not candidates:
        return None
    index = rng.choice(candidates)
    original = int(_strip_token(tokens[index]))
    wrong = original + rng.choice([1, 2, -1]) if original > 0 else original + 1
    if wrong < 0:
        wrong = original + 1
    phrase = (f"{wrong}, äh nein, doch {original}" if lang == "de"
              else f"{wrong}, uh no, actually {original}")
    tokens[index] = phrase
    return " ".join(tokens)


CORRUPTIONS = {
    "strip_final_punct": _corrupt_strip_final_punct,
    "remove_commas": _corrupt_remove_commas,
    "lowercase_first": _corrupt_lowercase_first,
    "german_noun_lowercase": _corrupt_german_noun_lowercase,
    "filler_insert": _corrupt_filler_insert,
    "duplicate_word": _corrupt_duplicate_word,
    "drop_word": _corrupt_drop_word,
    "homophone_swap": _corrupt_homophone_swap,
    "digits_to_words": _corrupt_digits_to_words,
    "self_correction": _corrupt_self_correction,
}


def load_seed(path):
    records = []
    for line in Path(path).read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line:
            record = json.loads(line)
            if record.get("lang") in FILLERS and record.get("text"):
                records.append(record)
    return records


def corrupt_variant(text, lang, rng, max_errors=2):
    names = list(CORRUPTIONS)
    rng.shuffle(names)
    # Apply a spoken self-correction last so later corruptions cannot mangle
    # the correction phrase itself ("…, äh nein, doch 3").
    if "self_correction" in names[:max_errors]:
        names.remove("self_correction")
        names.insert(max_errors - 1, "self_correction")
    applied = []
    current = text
    for name in names:
        if len(applied) >= max_errors:
            break
        candidate = CORRUPTIONS[name](current, rng, lang)
        if candidate is not None and candidate != current:
            current = candidate
            applied.append(name)
    return current, applied


def generate_pairs(seed_records, variants=4, seed=20261212):
    pairs = []
    for index, record in enumerate(seed_records):
        for variant in range(variants):
            rng = random.Random(seed * 1_000_003 + index * 10_009 + variant)
            raw, errors = corrupt_variant(record["text"], record["lang"], rng)
            if not errors or raw == record["text"]:
                continue
            pairs.append({
                "lang": record["lang"],
                "raw": raw,
                "reference": record["text"],
                "errors": errors,
                "source_index": index,
            })
    return pairs


def write_pairs(pairs, out):
    out = Path(out)
    out.parent.mkdir(parents=True, exist_ok=True)
    with out.open("w", encoding="utf-8") as handle:
        for pair in pairs:
            handle.write(json.dumps(pair, ensure_ascii=False) + "\n")
    return out
