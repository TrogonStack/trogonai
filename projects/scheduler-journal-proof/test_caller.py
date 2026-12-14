import unittest

from caller import UnsupportedCaller, functions


MIR = """fn caller(_1: bool) -> u64 {
    let mut _0: u64;

    bb0: {
        switchInt(copy _1) -> [0: bb1, otherwise: bb2];
    }

    bb1: {
        _0 = const 7_u64;
        return;
    }

    bb2: {
        goto -> bb2;
    }
}
"""


class CallerTests(unittest.TestCase):
    def test_pinned_mir_retains_conditional_and_loop_edges(self):
        program, = functions(MIR)
        self.assertEqual(program.name, "caller")
        self.assertEqual(program.successors(0), (1, 2))
        self.assertEqual(program.successors(1), ())
        self.assertEqual(program.successors(2), (2,))

    def test_missing_target_fails_closed(self):
        with self.assertRaisesRegex(UnsupportedCaller, "target"):
            functions(MIR.replace("otherwise: bb2", "otherwise: bb9"))

    def test_unknown_terminator_fails_closed(self):
        with self.assertRaisesRegex(UnsupportedCaller, "terminator"):
            functions(MIR.replace("return;", "unknown_control_flow;"))

    def test_array_type_inside_assert_keeps_the_full_terminator(self):
        text = MIR.replace("switchInt(copy _1) -> [0: bb1, otherwise: bb2];",
            'assert(copy _1, "aligned", <[u8; 1]>::ALIGN) -> [success: bb1, unwind unreachable];')
        program, = functions(text)
        self.assertEqual(program.successors(0), (1,))

    def test_non_function_display_text_cannot_hide_a_function(self):
        text = 'allocation display "\n' + MIR.replace('const 7_u64', 'const "value"')
        program, = functions(text)
        self.assertEqual(program.name, "caller")


if __name__ == "__main__":
    unittest.main()
