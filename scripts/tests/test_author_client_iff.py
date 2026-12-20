from __future__ import annotations

import importlib.util
import json
import pathlib
import struct
import sys
import tempfile
import unittest
import zipfile

ROOT = pathlib.Path(__file__).resolve().parents[2]


def load_script(name: str, path: pathlib.Path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


author = load_script("author_client_iff", ROOT / "scripts" / "author-client-iff.py")
extract = load_script("extract_client_iff", ROOT / "scripts" / "extract-client-iff.py")


def retail_pak(entries: list[tuple[str, bytes]]) -> bytes:
    key = author.REGION_KEYS["us"]
    body = bytearray()
    table_data = bytearray()
    for name, data in entries:
        offset = len(body)
        packed = author.literal_lz2(data)
        body.extend(packed)
        path = author.encode_pak_path(name)
        padded = path + b"\xcd" * ((-len(path)) % 8)
        encrypted_path = author.encipher(key, padded)
        raw = bytearray(
            struct.pack(
                "<BBIII",
                len(encrypted_path),
                author.PAK_ENTRY_XTEA_LZ2,
                offset,
                len(packed),
                len(data),
            )
        )
        metadata = author.encipher(key, bytes(raw[2:6] + raw[10:14]))
        raw[2:6] = metadata[:4]
        raw[10:14] = metadata[4:]
        table_data.extend(raw)
        table_data.extend(encrypted_path)
    return bytes(body + table_data + struct.pack("<IIB", len(body), len(entries), 0x12))


def table(rows: list[tuple[int, int, int]]) -> bytes:
    record_size = 0x70
    data = bytearray(struct.pack("<HHI", len(rows), 13, 1))
    for type_id, price, flag in rows:
        row = bytearray(record_size)
        struct.pack_into("<I", row, 0, 1)
        struct.pack_into("<I", row, author.TYPE_ID_OFFSET, type_id)
        struct.pack_into("<I", row, author.PRICE_OFFSET, price)
        row[author.SHOP_FLAG_OFFSET] = flag
        data.extend(row)
    return bytes(data)


class AuthorClientIffTests(unittest.TestCase):
    def make_source(self, root: pathlib.Path, rows: list[tuple[int, int, int]]) -> pathlib.Path:
        source = root / "base.iff"
        with zipfile.ZipFile(source, "w", zipfile.ZIP_DEFLATED) as archive:
            archive.writestr("ClubSet.iff", table(rows))
            archive.writestr("Untouched.iff", b"opaque")
        return source

    def test_card_slots_write_part_counts_and_leave_other_rows(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            source = root / "base.iff"
            record_size = 544
            part = bytearray(struct.pack("<HHI", 2, 13, 1))
            for type_id in (0x081840E7, 0x08006007):
                row = bytearray(record_size)
                struct.pack_into("<I", row, 0, 1)
                struct.pack_into("<I", row, author.TYPE_ID_OFFSET, type_id)
                struct.pack_into("<3H", row, 0x210, 0, 1, 0)
                part.extend(row)
            with zipfile.ZipFile(source, "w", zipfile.ZIP_DEFLATED) as archive:
                archive.writestr("ClubSet.iff", table([(0x10000001, 5000, 0x20)]))
                archive.writestr("Part.iff", bytes(part))
            catalog = root / "catalog.json"
            catalog.write_text(
                json.dumps(
                    {
                        "version": 1,
                        "managed_tables": ["ClubSet.iff"],
                        "offers": [
                            {"table": "ClubSet.iff", "type_id": "0x10000001", "price": 10}
                        ],
                        "card_slots": [
                            {"type_id": "0x081840e7", "character": 3, "caddie": 1, "npc": 2}
                        ],
                    }
                ),
                encoding="utf-8",
            )
            managed, offers, invent = author.load_catalog(catalog)
            slots = author.load_card_slots(catalog)
            destination = root / "custom.iff"
            report: list[dict[str, object]] = []
            author.author_archive(
                source, destination, managed, offers, invent, None, slots, report
            )
            with zipfile.ZipFile(destination) as archive:
                authored = archive.read("Part.iff")
            first = author.HEADER_BYTES
            self.assertEqual(struct.unpack_from("<3H", authored, first + 0x210), (3, 1, 2))
            self.assertEqual(
                struct.unpack_from("<3H", authored, first + record_size + 0x210), (0, 1, 0)
            )
            self.assertEqual(authored[record_size + first :], bytes(part)[record_size + first :])
            self.assertEqual(report[0]["original"], {"character": 0, "caddie": 1, "npc": 0})

    def test_card_slots_refuse_a_non_part_or_out_of_range_count(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            catalog = pathlib.Path(temporary) / "catalog.json"
            for row in (
                {"type_id": "0x10000001", "character": 1},
                {"type_id": "0x081840e7", "npc": 5},
                {"type_id": "0x081840e7", "caddie": True},
            ):
                catalog.write_text(json.dumps({"version": 1, "card_slots": [row]}))
                with self.assertRaises(author.AuthorError):
                    author.load_card_slots(catalog)

    def test_writes_currency_banners_listing_and_sale_window(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            source = root / "base.iff"
            rows = bytearray(struct.pack("<HHI", 2, 13, 1))
            for type_id, banner in ((0x10000001, 0x02), (0x10000002, 0x00)):
                row = bytearray(0xA8)
                struct.pack_into("<I", row, 0, 1)
                struct.pack_into("<I", row, author.TYPE_ID_OFFSET, type_id)
                struct.pack_into("<I", row, author.PRICE_OFFSET, 100)
                row[author.SHOP_FLAG_OFFSET] = 0x20
                row[author.BANNER_OFFSET] = banner
                rows.extend(row)
            with zipfile.ZipFile(source, "w", zipfile.ZIP_DEFLATED) as archive:
                archive.writestr("ClubSet.iff", bytes(rows))
            catalog = root / "catalog.json"
            catalog.write_text(
                json.dumps(
                    {
                        "version": 1,
                        "managed_tables": ["ClubSet.iff"],
                        "offers": [
                            {
                                "table": "ClubSet.iff",
                                "type_id": "0x10000001",
                                "price": 300,
                                "currency": "cookie",
                                "is_new": True,
                                "sale_start": "2026-12-06T00:00:00Z",
                                "sale_end": "2027-01-01T12:30:00Z",
                            },
                            {
                                "table": "ClubSet.iff",
                                "type_id": "0x10000002",
                                "pang": 50,
                                "listed": False,
                                "is_hot": True,
                            },
                        ],
                    }
                ),
                encoding="utf-8",
            )
            managed, offers, _ = author.load_catalog(catalog)
            destination = root / "custom.iff"
            author.author_archive(source, destination, managed, offers)
            with zipfile.ZipFile(destination) as archive:
                authored = archive.read("ClubSet.iff")
            first = author.HEADER_BYTES
            second = first + 0xA8
            self.assertEqual(authored[first + author.SHOP_FLAG_OFFSET], 0x21, "listed, Cookie")
            self.assertEqual(authored[first + author.BANNER_OFFSET], 0x03, "New added, Hot kept")
            self.assertEqual(struct.unpack_from("<I", authored, first + author.PRICE_OFFSET)[0], 300)
            self.assertEqual(struct.unpack_from("<I", authored, first + author.DATE_ACTIVE_OFFSET)[0], 1)
            # 2026-12-06 is a Sunday; 2027-01-01 a Friday.
            self.assertEqual(
                struct.unpack_from("<8H", authored, first + author.DATE_START_OFFSET),
                (2026, 12, 0, 6, 0, 0, 0, 0),
            )
            self.assertEqual(
                struct.unpack_from("<8H", authored, first + author.DATE_END_OFFSET),
                (2027, 1, 5, 1, 12, 30, 0, 0),
            )
            self.assertEqual(authored[second + author.SHOP_FLAG_OFFSET], 0x00, "unlisted, Pang")
            self.assertEqual(authored[second + author.BANNER_OFFSET], 0x02, "Hot")
            self.assertEqual(struct.unpack_from("<I", authored, second + author.PRICE_OFFSET)[0], 50)
            self.assertEqual(struct.unpack_from("<I", authored, second + author.DATE_ACTIVE_OFFSET)[0], 0)

    def test_refuses_a_bad_currency_or_half_a_window(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            catalog = pathlib.Path(temporary) / "catalog.json"
            for offer in (
                {"table": "ClubSet.iff", "type_id": 1, "price": 5, "currency": "points"},
                {"table": "ClubSet.iff", "type_id": 1, "price": 5, "sale_start": "2026-12-06T00:00:00Z"},
                {
                    "table": "ClubSet.iff",
                    "type_id": 1,
                    "price": 5,
                    "sale_start": "2027-01-01T00:00:00Z",
                    "sale_end": "2026-01-01T00:00:00Z",
                },
                {"table": "ClubSet.iff", "type_id": 1, "price": 5, "is_new": "yes"},
            ):
                catalog.write_text(
                    json.dumps({"version": 1, "managed_tables": ["ClubSet.iff"], "offers": [offer]}),
                    encoding="utf-8",
                )
                with self.assertRaises(author.AuthorError, msg=str(offer)):
                    author.load_catalog(catalog)

    def test_authors_only_declared_offers_and_builds_readable_basic_pak(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            source = self.make_source(
                root,
                [(0x10000001, 5000, 0x20), (0x10000002, 6000, 0x21)],
            )
            catalog = root / "catalog.json"
            catalog.write_text(
                json.dumps(
                    {
                        "version": 1,
                        "managed_tables": ["ClubSet.iff"],
                        "offers": [
                            {"table": "ClubSet.iff", "type_id": "0x10000002", "pang": 1234}
                        ],
                    }
                ),
                encoding="utf-8",
            )
            managed, offers, invent = author.load_catalog(catalog)
            destination = root / "custom.iff"
            report = author.author_archive(source, destination, managed, offers)
            self.assertEqual(report[0]["type_id"], "0x10000002")

            with zipfile.ZipFile(destination) as archive:
                authored = archive.read("ClubSet.iff")
                self.assertEqual(archive.read("Untouched.iff"), b"opaque")
            first = author.HEADER_BYTES
            second = first + 0x70
            self.assertEqual(authored[first + author.SHOP_FLAG_OFFSET], 0)
            self.assertEqual(
                struct.unpack_from("<I", authored, first + author.PRICE_OFFSET)[0],
                author.CLIENT_UNAVAILABLE_PRICE,
            )
            self.assertEqual(
                authored[second + author.SHOP_FLAG_OFFSET],
                0x20,
                "a Pang offer clears the retail cash bit and keeps every other bit",
            )
            self.assertEqual(
                authored[second + author.BANNER_OFFSET],
                0,
                "no banner was asked for, so the row keeps its own",
            )
            self.assertEqual(struct.unpack_from("<I", authored, second + author.PRICE_OFFSET)[0], 1234)

            pak = author.build_basic_pak("data/pangya_gb.iff", destination.read_bytes())
            data_size = len(destination.read_bytes())
            path_size = len(b"data/pangya_gb.iff")
            self.assertEqual(pak[data_size + 14 + path_size], 0)
            entries = extract.read_file_table(pak, extract.REGION_KEYS["us"])
            self.assertEqual(entries[0][0], "data/pangya_gb.iff")
            self.assertEqual(extract.entry_bytes(pak, entries[0][1]), destination.read_bytes())

            # A production run writes the server tables from this exact authored ZIP, never
            # from a separately edited copy.
            # Server-only tables are written at their real client widths, narrower than any
            # priced shop record, so the unpriced path is exercised as a real publish runs it.
            server_only_widths = {
                "Enchant.iff": 16,
                "QuestItem.iff": 196,
                "QuestStuff.iff": 192,
                # The PAK table's real 1,512-byte records (issue #9).
                "Achievement.iff": 1512,
                # The PAK's real Magic Box widths (issue #19).
                "CadieMagicBox.iff": 140,
                "CadieMagicBoxRandom.iff": 16,
                # The PAK's real club workshop widths (issue #18).
                "ClubSetWorkShopLevelUpLimit.iff": 20,
                "ClubSetWorkShopLevelUpProb.iff": 24,
                "ClubSetWorkShopRankUpExp.iff": 28,
                "CutinInfomation.iff": 208,
                "CharacterMastery.iff": 60,
                "PointShop.iff": 20,
                "GrandPrixData.iff": 816,
                "GrandPrixConditionEquip.iff": 528,
                "GrandPrixRankReward.iff": 76,
                "GrandPrixSpecialHole.iff": 20,
                "GrandPrixAIOptionalData.sff": 604,
                "LevelUpPrizeItem.iff": 192,
                "TimeLimitItem.iff": 100,
            }
            for required in author.SERVER_TABLE_KINDS:
                if required == "ClubSet.iff":
                    continue
                with zipfile.ZipFile(destination, "a", zipfile.ZIP_DEFLATED) as archive:
                    if required in server_only_widths:
                        width = server_only_widths[required]
                        archive.writestr(
                            required, struct.pack("<HHI", 2, 0, 13) + bytes(2 * width)
                        )
                    else:
                        archive.writestr(required, table([(0x10000003, 1, 0x20)]))
            server_dir = root / "server-iff"
            server_report = author.write_server_iff_directory(destination, server_dir)
            self.assertEqual((server_dir / "ClubSet.iff").read_bytes(), authored)
            self.assertEqual(len(server_report["files"]), len(author.SERVER_TABLE_KINDS))
            self.assertIn("manifest_version = 3", (server_dir / "manifest.toml").read_text())
            # Stat upgrade prices ship with every publish (issue #17).
            self.assertIn('filename = "Enchant.iff"', (server_dir / "manifest.toml").read_text())
            self.assertIn('kind = "enchant"', (server_dir / "manifest.toml").read_text())
            # Daily quest tables ship with every publish (issue #8).
            for filename, kind in (("QuestItem.iff", "quest_item"), ("QuestStuff.iff", "quest_stuff")):
                self.assertIn(f'filename = "{filename}"', (server_dir / "manifest.toml").read_text())
                self.assertIn(f'kind = "{kind}"', (server_dir / "manifest.toml").read_text())
            self.assertIn("record_size = 196", (server_dir / "manifest.toml").read_text())
            # Achievement definitions ship with every publish (issue #9).
            self.assertIn('filename = "Achievement.iff"', (server_dir / "manifest.toml").read_text())
            self.assertIn('kind = "achievement"', (server_dir / "manifest.toml").read_text())
            self.assertIn("record_size = 1512", (server_dir / "manifest.toml").read_text())
            # Magic Box tables ship with every publish (issue #19).
            for filename, kind in (
                ("CadieMagicBox.iff", "caddie_magic_box"),
                ("CadieMagicBoxRandom.iff", "caddie_magic_box_random"),
            ):
                self.assertIn(f'filename = "{filename}"', (server_dir / "manifest.toml").read_text())
                self.assertIn(f'kind = "{kind}"', (server_dir / "manifest.toml").read_text())
            self.assertIn("record_size = 140", (server_dir / "manifest.toml").read_text())
            # The server reads at most `MAX_MANIFEST_FILES` (48) tables.
            self.assertLessEqual(len(author.SERVER_TABLE_KINDS), 48)

            retail_pak = author.build_retail_pak(
                "data/pangya_gb.iff", destination.read_bytes(), "us"
            )
            retail_entries = extract.read_file_table(retail_pak, extract.REGION_KEYS["us"])
            self.assertEqual(retail_entries[0][0], "data/pangya_gb.iff")
            self.assertEqual(retail_entries[0][1]["type"], author.PAK_ENTRY_XTEA_LZ2)
            self.assertEqual(
                extract.entry_bytes(retail_pak, retail_entries[0][1]), destination.read_bytes()
            )

    def test_overlay_carries_item_buff_rows_into_an_empty_base_table(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            source = root / "base.iff"
            with zipfile.ZipFile(source, "w", zipfile.ZIP_DEFLATED) as archive:
                archive.writestr("ClubSet.iff", table([(0x10000001, 5000, 0x20)]))
                # The U.S. PAK's buff table: a header and no rows.
                archive.writestr("TimeLimitItem.iff", struct.pack("<HHI", 0, 24, 13))
            buffs = struct.pack("<HHI", 1, 65, 13) + bytes(100)
            overlay = root / "loose.iff"
            with zipfile.ZipFile(overlay, "w", zipfile.ZIP_DEFLATED) as archive:
                archive.writestr("TimeLimitItem.iff", buffs)
            offers = [author.Offer("ClubSet.iff", 0x10000001, 100)]
            loaded = author.load_overlays(overlay, ["TimeLimitItem.iff"])
            destination = root / "custom.iff"
            author.author_archive(source, destination, ["ClubSet.iff"], offers, False, loaded)
            with zipfile.ZipFile(destination) as archive:
                self.assertEqual(archive.read("TimeLimitItem.iff"), buffs)

            # A different record width than the base's rows is refused.
            with zipfile.ZipFile(source, "a") as archive:
                archive.writestr("Wide.iff", struct.pack("<HHI", 1, 0, 13) + bytes(96))
            with self.assertRaises(author.AuthorError):
                author.author_archive(
                    source,
                    root / "bad.iff",
                    ["ClubSet.iff"],
                    offers,
                    False,
                    {"Wide.iff": buffs},
                )

    def test_an_empty_optional_server_table_is_left_out_of_the_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            archive_path = root / "authored.iff"
            with zipfile.ZipFile(archive_path, "w") as archive:
                for name in author.SERVER_TABLE_KINDS:
                    if name == "TimeLimitItem.iff":
                        archive.writestr(name, struct.pack("<HHI", 0, 24, 13))
                    else:
                        archive.writestr(name, struct.pack("<HHI", 1, 0, 13) + bytes(16))
            report = author.write_server_iff_directory(archive_path, root / "server")
            names = [entry["filename"] for entry in report["files"]]
            self.assertNotIn("TimeLimitItem.iff", names)
            self.assertEqual(len(names), len(author.SERVER_TABLE_KINDS) - 1)

    def test_rebuilds_the_winning_pak_without_touching_other_entries(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            source = root / "base.pak"
            original = retail_pak(
                [
                    ("data/pangya_gb.iff", b"old catalog"),
                    ("data/opaque.bin", b"must survive byte-for-byte"),
                ]
            )
            source.write_bytes(original)
            original_list_offset = struct.unpack_from("<I", original, len(original) - 9)[0]
            destination = root / "rebuilt.pak"
            report = author.replace_pak_entry(
                source,
                destination,
                "data/pangya_gb.iff",
                b"new authored catalog",
                "us",
            )

            rebuilt = destination.read_bytes()
            self.assertEqual(rebuilt[:original_list_offset], original[:original_list_offset])
            self.assertEqual(report["old_list_offset"], original_list_offset)
            self.assertGreater(report["new_list_offset"], original_list_offset)
            entries = extract.read_file_table(rebuilt, extract.REGION_KEYS["us"])
            decoded = {name: extract.entry_bytes(rebuilt, metadata) for name, metadata in entries}
            self.assertEqual(decoded["data/pangya_gb.iff"], b"new authored catalog")
            self.assertEqual(decoded["data/opaque.bin"], b"must survive byte-for-byte")

            missing = root / "missing.pak"
            with self.assertRaisesRegex(author.AuthorError, "exactly once"):
                author.replace_pak_entry(
                    source,
                    missing,
                    "data/not-present.iff",
                    b"replacement",
                    "us",
                )
            self.assertFalse(missing.exists())

    def test_refuses_to_invent_shop_metadata_for_an_unsold_row(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            source = self.make_source(root, [(0x10000001, 5000, 0)])
            catalog = root / "catalog.json"
            catalog.write_text(
                json.dumps(
                    {
                        "version": 1,
                        "managed_tables": ["ClubSet.iff"],
                        "offers": [
                            {"table": "ClubSet.iff", "type_id": 0x10000001, "pang": 1}
                        ],
                    }
                ),
                encoding="utf-8",
            )
            managed, offers, invent = author.load_catalog(catalog)
            with self.assertRaisesRegex(author.AuthorError, "refusing to invent"):
                author.author_archive(source, root / "custom.iff", managed, offers)

    def test_a_never_sold_row_stays_refused_unless_explicitly_opted_into(self) -> None:
        """The default must keep refusing; the opt-in must be the only way through.

        Listing a row the client never listed may mean listing one with no icon and no
        description, so it is the operator's call and never a silent default.
        """
        with self.assertRaisesRegex(author.AuthorError, "refusing to invent"):
            author.pang_shop_flag(0x00, "Part.iff", 0x08000800)
        # 0x20 on its own is attested: 104 pristine Skin rows and 9 Part rows carry exactly it.
        self.assertEqual(
            author.pang_shop_flag(0x00, "Part.iff", 0x08000800, invent=True), 0x20
        )

    def test_authoring_sets_the_listed_bit_and_preserves_every_other(self) -> None:
        """The regression this whole model exists to prevent.

        Under the previous model these rows authored to 0x02, 0x02 and 0x62 — priced, sold by
        the server, and never drawn by the client. SSAF, wings and rings were all shaped this
        way, which is how 6,624 of 9,235 offers became invisible.
        """
        self.assertEqual(author.pang_shop_flag(0x06, "Part.iff", 0x08006024), 0x26)
        self.assertEqual(author.pang_shop_flag(0x01, "ClubSet.iff", 0x10000001), 0x21)
        self.assertEqual(author.pang_shop_flag(0x66, "Part.iff", 0x08000800), 0x66)

    def test_already_listed_rows_are_left_exactly_as_they_are(self) -> None:
        """The bytes a real client was proven to render must not move.

        See docs/evidence/REAL_CLIENT_SHOP_2026-08-09.md — 0x21 and 0x22 rows rendered and were
        purchasable, so setting a bit they already carry must be a no-op.
        """
        for flag in (0x20, 0x21, 0x22, 0x60, 0x61, 0x62, 0xA0, 0xE0):
            self.assertEqual(author.pang_shop_flag(flag, "Item.iff", 0x18000000), flag)

    def test_no_shop_flag_is_ever_authored_without_the_listed_bit(self) -> None:
        """Exhaustive over the byte, because the failure mode is silent on both sides."""
        for original in range(1, 256):
            authored = author.pang_shop_flag(original, "Part.iff", 0x08000800, invent=True)
            self.assertTrue(
                authored & author.SHOP_LISTED_BIT,
                f"{original:#04x} authored to unlisted {authored:#04x}",
            )


class ServerOnlyTableShapeTests(unittest.TestCase):
    """Server-only tables such as Enchant.iff are narrower than any priced shop record."""

    def narrow_table(self) -> bytes:
        count, record_size = 3, 16
        return struct.pack("<HHI", count, 0, 13) + bytes(count * record_size)

    def test_unpriced_shape_accepts_narrow_records(self) -> None:
        self.assertEqual(author.table_shape(self.narrow_table(), "Enchant.iff", priced=False), (3, 16))

    def test_priced_shape_still_rejects_narrow_records(self) -> None:
        with self.assertRaises(author.AuthorError):
            author.table_shape(self.narrow_table(), "Enchant.iff")


if __name__ == "__main__":
    unittest.main()
