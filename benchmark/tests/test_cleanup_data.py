import unittest
from pathlib import Path

from federbench.cleanup_data import CORRUPTIONS, generate_pairs, load_seed

SEED_FILE = Path(__file__).resolve().parent.parent / "federbench" / "cleanup_seed.jsonl"


class CleanupDataTest(unittest.TestCase):
    def test_seed_file_has_german_and_english_sentences(self):
        records = load_seed(SEED_FILE)
        self.assertGreaterEqual(len([r for r in records if r["lang"] == "de"]), 30)
        self.assertGreaterEqual(len([r for r in records if r["lang"] == "en"]), 30)
        for record in records:
            self.assertTrue(record["text"][0].isupper(), record)
            self.assertTrue(record["text"].endswith((".", "?", "!")), record)

    def test_generation_is_deterministic_and_restores_reference(self):
        records = load_seed(SEED_FILE)
        first = generate_pairs(records, variants=3, seed=42)
        second = generate_pairs(records, variants=3, seed=42)
        self.assertEqual(first, second)
        self.assertTrue(first)
        for pair in first:
            self.assertNotEqual(pair["raw"], pair["reference"], pair)
            self.assertIn(pair["reference"], {r["text"] for r in records})
            self.assertTrue(pair["errors"])
            for error in pair["errors"]:
                self.assertIn(error, CORRUPTIONS)

    def test_self_correction_variant_keeps_original_number(self):
        records = [{"lang": "de", "text": "Wir brauchen 3 Instanzen für den Failover."}]
        pairs = generate_pairs(records, variants=40, seed=7)
        corrections = [p for p in pairs if "self_correction" in p["errors"]]
        self.assertTrue(corrections)
        for pair in corrections:
            self.assertIn("3 Instanzen", pair["reference"])
            self.assertIn("äh nein", pair["raw"])


if __name__ == "__main__":
    unittest.main()
