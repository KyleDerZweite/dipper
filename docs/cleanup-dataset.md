# Cleanup training data

Feder's planned cleanup model has one job: restore clean German/English text
from a raw dictation transcript. It does not need to chat, translate, or
summarize. This document records where its training pairs come from.

## Dataset sources checked (2026-12-12)

- Hugging Face hosts many small grammar-correction datasets, but the
  German/English ones are tiny or obscure (hundreds of downloads, often
  single-language or machine-generated). Community grammar-correction GGUF
  fine-tunes exist (e.g. on Qwen1.5-0.5B), with a few hundred downloads each —
  candidates to benchmark, not trusted defaults.
- `grammarly/coedit` is a large English instruction-editing dataset
  (grammar correction among its tasks). It is a possible external validation
  source; it is not bundled here.
- The classic learner corpora (Lang-8, FCE, NUCLE, W&I/LOCNESS from BEA 2019)
  target learner errors, not ASR transcripts, and carry restrictive terms.
- No usable German grammar-correction corpus was found on Hugging Face.

Conclusion: generate the pairs synthetically from clean seed text. That
matches the actual input distribution (raw whisper.cpp transcripts) and keeps
licensing clean.

## Generation

`federbench make-cleanup-data` (see `benchmark/federbench/cleanup_data.py`)
takes clean seed sentences (`cleanup_seed.jsonl`, German and English
technical-dictation style) and injects small errors with a seeded RNG:

- missing final punctuation, removed commas, lowercased first letter
- German noun lowercasing (`Absätze` -> `absätze`)
- filled pauses inserted (`äh`, `ähm`, `uh`, `like`)
- duplicated or dropped words
- homophone swaps (`das`/`dass`, `their`/`there`)
- digits replaced by number words (`4` -> `vier`/`four`)
- spoken self-corrections (`2, äh nein, doch 3` -> the original `3`)

Each output row is `{lang, raw, reference, errors, source_index}` where
`reference` is always the untouched seed sentence. Generation is deterministic
for a given `--seed` and variant count.

Scaling path: grow the seed corpus with clean text we own (e.g. corrected
Journal transcripts exported locally, public-domain sentences) rather than
adding new corruption types.

## Fine-tuning direction

Train a small base model (Qwen3.5-0.8B class, or the shortlisted SmolLM3-3B
experiment from `recognition-cleanup-research.md`) with LoRA on these pairs.
Evaluate with `federbench` cleanup chains plus the accepted spoken
self-correction suite in `pilot.md`: a candidate only ships if it beats raw
output there without degrading literal cases (negation, numbers, DE/EN
code-switching). See issue #54.
