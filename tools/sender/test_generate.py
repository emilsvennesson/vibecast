import json
import tempfile
import unittest
from pathlib import Path

from generate import generate


class GeneratorTests(unittest.TestCase):
    def test_only_declared_shapes_are_exported(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "provider"
            source = """
                import foo from "https://a.example/private";
                const ns = "urn:x-cast:org.example";
                context.addCustomMessageListener(ns, handler);
                const message = {type:"START", token:"private"};
                const reserved = "urn:x-cast:com.google.cast.receiver";
            """
            generate("FACECAFE", source, out, ["skip_intro"])
            review = json.loads((out / "review.json").read_text())
            self.assertEqual(review["namespaces"], ["urn:x-cast:org.example"])
            self.assertEqual(review["callbacks"], ["addCustomMessageListener"])
            self.assertEqual(review["importCount"], 1)
            self.assertEqual(
                json.loads((out / "start.json").read_text()), {"type": "START"}
            )
            self.assertIn("skip_intro", (out / "lib.rs").read_text())
            for path in out.iterdir():
                self.assertNotIn("private", path.read_text())
            with self.assertRaises(FileExistsError):
                generate("FACECAFE", "", out, [])
