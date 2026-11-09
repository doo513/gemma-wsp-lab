#!/usr/bin/env python3
import math
import pathlib
import struct
import tempfile
import unittest
from unittest.mock import patch
from astra_quant_experiment import zero_codes, summarize, audit_files
from astra_quant_apply import convert
from wsp_lab import q4_decode


class QuantTests(unittest.TestCase):
    def test_zero_codes_positive_negative_scales(self):
        for scale in (-2.0,-0.003,0.,0.004,4.):
            before=struct.pack("<e",scale)+bytes(range(16))
            after=zero_codes(before)
            self.assertEqual(before[:2],after[:2])
            self.assertEqual(after[2:],b"\x88"*16)
            self.assertEqual(q4_decode(after),[0.]*32)

    def test_invalid_block(self):
        with self.assertRaises(ValueError): zero_codes(b"\0"*17)
        with self.assertRaises(ValueError): zero_codes(struct.pack("<e",math.inf)+b"\0"*16)

    def test_portable_applier_matches_block_editor(self):
        blocks=[struct.pack("<e",(-1 if i%2 else 1)*(i+1)/1000)+bytes((i+j)%256 for j in range(16)) for i in range(256)]
        self.assertEqual(convert(b"".join(blocks)),b"".join(zero_codes(b) for b in blocks))
        with self.assertRaises(ValueError): convert(b"\0"*19)

    def test_format_not_substantive(self):
        rows=[dict(id="logic-dev-08",original_top_correct=False,modified_top_correct=True,
                   original_top_id=1,modified_top_id=2,margin_change=1)]
        self.assertEqual(summarize(rows)["net"],0)

    def test_independent_audit_accepts_only_code_region(self):
        import hashlib
        with tempfile.TemporaryDirectory() as d:
            a=pathlib.Path(d)/"a"; b=pathlib.Path(d)/"b"
            before=b"GGUF"+struct.pack("<e",1.)+b"\x01"*16+b"TAIL"
            a.write_bytes(before)
            b.write_bytes(before[:6]+b"\x88"*16+before[22:])
            layout=dict(cols=32,rows=1,address=4,nbytes=18,head_width=32)
            with patch("astra_quant_experiment.SOURCE_SHA_E4B",hashlib.sha256(before).hexdigest()):
                self.assertEqual(audit_files(a,b,layout,0)["changed_bytes"],16)
                b.write_bytes(before[:4]+b"\0\0"+b"\x88"*16+before[22:])
                with self.assertRaises(ValueError): audit_files(a,b,layout,0)


if __name__=="__main__": unittest.main()
