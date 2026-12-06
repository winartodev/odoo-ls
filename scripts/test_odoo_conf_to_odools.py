import os
import tempfile
import tomllib
import unittest

import odoo_conf_to_odools as m


class Case(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = os.path.realpath(self.tmp.name)
        for d in ("a", "b", "odoo", "sub/c"):
            os.makedirs(os.path.join(self.root, d))
        self.conf = os.path.join(self.root, "odoo.conf")
        self.toml = os.path.join(self.root, "odools.toml")

    def tearDown(self):
        self.tmp.cleanup()

    def write_conf(self, addons):
        with open(self.conf, "w") as f:
            f.write("[options]\naddons_path = %s\n" % addons)

    def run_main(self, *extra):
        return m.main([self.conf, "--odoo-path", os.path.join(self.root, "odoo"), *extra])

    def load(self):
        with open(self.toml, "rb") as f:
            return tomllib.load(f)["config"][0]

    def test_ac1_existing_paths_written_missing_skipped(self):
        gone = os.path.join(self.root, "gone")
        self.write_conf("%s/a,%s,%s/b" % (self.root, gone, self.root))
        self.assertEqual(self.run_main(), 0)
        cfg = self.load()
        self.assertEqual(cfg["addons_paths"], [self.root + "/a", self.root + "/b"])
        self.assertEqual(cfg["odoo_path"], self.root + "/odoo")
        self.assertEqual(cfg["python_path"], "python3")

    def test_ac2_strict_check_fails_on_missing_path(self):
        self.write_conf("%s/a,%s/b" % (self.root, self.root))
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(self.run_main("--check", "--strict"), 0)
        self.write_conf("%s/a,%s/b,%s/sub/c" % (self.root, self.root, self.root))
        self.assertEqual(self.run_main("--check", "--strict"), 1)

    def test_check_fails_on_conf_path_not_on_disk(self):
        self.write_conf("%s/a" % self.root)
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(self.run_main("--check"), 0)
        self.write_conf("%s/a,%s/gone" % (self.root, self.root))
        self.assertEqual(self.run_main("--check"), 1)

    def test_core_addons_not_an_extra(self):
        os.makedirs(os.path.join(self.root, "odoo", "odoo", "addons"))
        self.write_conf("%s/a" % self.root)
        self.assertEqual(self.run_main(), 0)
        with open(self.toml, "a") as f:
            f.write('# touched\n')
        text = open(self.toml).read().replace(
            '"%s/a",' % self.root,
            '"%s/a",\n  "%s/odoo/odoo/addons",' % (self.root, self.root))
        open(self.toml, "w").write(text)
        self.assertEqual(self.run_main("--check", "--strict"), 0)

    def test_check_does_not_write(self):
        self.write_conf("%s/a" % self.root)
        self.assertEqual(self.run_main("--check"), 1)
        self.assertFalse(os.path.exists(self.toml))

    def test_ac4_relative_paths(self):
        self.write_conf("a, ./sub/c, ../%s/b" % os.path.basename(self.root))
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(
            self.load()["addons_paths"],
            [self.root + "/a", self.root + "/sub/c", self.root + "/b"])

    def test_ac5_duplicates_and_spaces(self):
        self.write_conf(" %s/a , %s/a,, %s/b ,a" % (self.root, self.root, self.root))
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(self.load()["addons_paths"], [self.root + "/a", self.root + "/b"])


if __name__ == "__main__":
    unittest.main()
