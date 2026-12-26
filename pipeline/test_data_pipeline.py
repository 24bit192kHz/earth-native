from http.client import IncompleteRead
import importlib.util
import io
import os
import json
from pathlib import Path
import tempfile
import time
import unittest
import unittest.mock
from unittest.mock import patch

import numpy as np
from PIL import Image
import os
import bcn
import cloud_detail
import cloud_veil
import cloud_wind
import data_pipeline as pipeline

# The weather job's imagery step reaches GIBS/EUMETView; tests stay offline.
os.environ["EARTH_NATIVE_NO_CLOUD_DETAIL"] = "1"
os.environ["EARTH_NATIVE_NO_CLOUD_VEIL"] = "1"
os.environ["EARTH_NATIVE_NO_CLOUD_WIND"] = "1"
os.environ["EARTH_NATIVE_NO_GLM"] = "1"


class DataPipelineTests(unittest.TestCase):
    def test_cloud_observation_survives_failed_updates_and_generation_cleanup(self):
        from datetime import datetime, timezone, timedelta
        now = datetime(2026, 10, 5, 12, tzinfo=timezone.utc)
        index = "\n".join([
            "1:0:d=x:TCDC:entire atmosphere:anl:", "2:100:d=x:CAPE:surface:anl:",
            "3:400:d=x:PRATE:surface:anl:",
            "4:600:d=x:CWAT:entire atmosphere (considered as a single layer):anl:",
            "5:900:d=x:LCDC:low cloud layer:anl:", "6:1000:d=x:TMP:surface:anl:",
            "7:1200:d=x:TMP:2 m above ground:anl:"])
        with tempfile.TemporaryDirectory() as directory, patch.object(pipeline, "DATA", Path(directory)), \
                patch.object(pipeline, "CLOUD_SIZE", (4, 2)), patch.object(pipeline, "datetime") as clock, \
                patch.object(pipeline, "download", return_value=index.encode()), \
                patch.object(pipeline, "aurora_field", return_value=(np.zeros((720, 1440), np.uint8), 0)), \
                patch.object(pipeline, "aerosol_field", side_effect=OSError("offline")), \
                patch.object(pipeline, "sea_ice_field", side_effect=OSError("offline")), \
                patch.object(pipeline, "live_clouds", side_effect=OSError("offline")):
            root = Path(directory) / "weather"
            old = root / "20261005T12-1791199800"
            fields = pipeline.preview(old, "fields", np.zeros((720, 1440, 3), np.uint8))
            clouds = pipeline.preview(old, "clouds", np.ones((2, 4, 3), np.uint8))
            np.save(root / "gfs-low-cloud.npy", np.zeros((720, 1440), np.float16))
            np.save(root / "gfs-skin.npy", np.full((720, 1440), 290.0, np.float32))
            observation = int((now - timedelta(hours=1)).timestamp())
            existing = dict(packing_version=4, valid_unix_utc=int(now.timestamp()),
                            texture=str(old / fields["file"]), sha256=fields["sha256"],
                            clouds_texture=str(old / clouds["file"]), clouds_sha256=clouds["sha256"],
                            clouds_unix_utc=observation, aerosol_unix_utc=observation - 3600)
            pipeline.atomic_json(root / "current.json", existing)
            for minutes in (0, 30, 60):
                clock.now.return_value = now + timedelta(minutes=minutes)
                result = pipeline.weather()
                self.assertEqual(result["clouds_texture"], existing["clouds_texture"])
                self.assertEqual(result["clouds_unix_utc"], observation)
                self.assertEqual(result["aerosol_unix_utc"], observation - 3600)
                self.assertTrue(Path(result["clouds_texture"]).is_file())
            self.assertEqual(len(list(root.glob("20261005T12-*"))), 3)  # two GFS + retained clouds
            # One-day observation limit: age the observation rather than the
            # clock (a later clock would fetch GFS cycles this mock lacks).
            current = json.loads((root / "current.json").read_text())
            current["clouds_unix_utc"] = int((now + timedelta(hours=5)).timestamp()) - pipeline.RETAIN_CLOUDS_SECONDS
            pipeline.atomic_json(root / "current.json", current)
            clock.now.return_value = now + timedelta(hours=5)
            self.assertFalse(pipeline.retained_cloud_metadata(current, clock.now.return_value))
            current["clouds_unix_utc"] += 60
            self.assertTrue(pipeline.retained_cloud_metadata(current, clock.now.return_value))
            expired = pipeline.weather()
            self.assertNotIn("clouds_texture", expired)
            self.assertFalse(old.exists())

    def test_generation_written_after_a_cycle_fallback_survives_cleanup(self):
        # The newest cycle is not published yet, so the update falls back to
        # an older one: its generation name sorts before the newer cycle's
        # generations but is the one current.json now points at.
        self._fallback_update(OSError("cycle not published yet"))

    def test_truncated_response_falls_back_to_an_older_cycle(self):
        # http.client.IncompleteRead is not an OSError.
        self._fallback_update(IncompleteRead(b"partial", 100))

    def test_an_unexpected_error_falls_back_to_an_older_cycle(self):
        # A reader's own error type (KeyError, IndexError, an eccodes error)
        # is none of the network errors the loop expected.
        self._fallback_update(KeyError("unexpected field"))

    def _one_update(self, aurora=None, aerosol=None, sea_ice=None, clouds=None, current=None):
        """One weather() run on the 12 UTC cycle with every source faked.
        Each argument is the exception that source raises (default: offline)."""
        from datetime import datetime, timezone, timedelta
        now = datetime(2026, 10, 5, 12, tzinfo=timezone.utc)
        index = "\n".join([
            "1:0:d=x:TCDC:entire atmosphere:anl:", "2:100:d=x:CAPE:surface:anl:",
            "3:400:d=x:PRATE:surface:anl:",
            "4:600:d=x:CWAT:entire atmosphere (considered as a single layer):anl:",
            "5:900:d=x:LCDC:low cloud layer:anl:", "6:1000:d=x:TMP:surface:anl:",
            "7:1200:d=x:TMP:2 m above ground:anl:"])
        aurora_patch = dict(side_effect=aurora) if aurora else dict(return_value=(np.zeros((720, 1440), np.uint8), 0))
        with tempfile.TemporaryDirectory() as directory, patch.object(pipeline, "DATA", Path(directory)), \
                patch.object(pipeline, "CLOUD_SIZE", (4, 2)), patch.object(pipeline, "datetime") as clock, \
                patch.object(pipeline, "download", return_value=index.encode()), \
                patch.object(pipeline, "decode_grib", return_value=np.zeros((720, 1440), np.float64)), \
                patch.object(pipeline, "aurora_field", **aurora_patch), \
                patch.object(pipeline, "aerosol_field", side_effect=aerosol or OSError("offline")), \
                patch.object(pipeline, "sea_ice_field", side_effect=sea_ice or OSError("offline")), \
                patch.object(pipeline, "live_clouds", side_effect=clouds or OSError("offline")):
            root = Path(directory) / "weather"
            old = root / "20261005T12-1791199800"
            fields = pipeline.preview(old, "fields", np.zeros((720, 1440, 3), np.uint8))
            cover = pipeline.preview(old, "clouds", np.ones((2, 4, 3), np.uint8))
            np.save(root / "gfs-low-cloud.npy", np.zeros((720, 1440), np.float16))
            np.save(root / "gfs-skin.npy", np.full((720, 1440), 290.0, np.float32))
            observation = int((now - timedelta(hours=1)).timestamp())
            existing = dict(packing_version=4, valid_unix_utc=int(now.timestamp()),
                            texture=str(old / fields["file"]), sha256=fields["sha256"],
                            clouds_texture=str(old / cover["file"]), clouds_sha256=cover["sha256"],
                            clouds_unix_utc=observation, aerosol_unix_utc=observation - 3600)
            if current is None:
                pipeline.atomic_json(root / "current.json", existing)
            else:
                (root / "current.json").write_text(current)
            clock.now.return_value = now
            result = pipeline.weather()
            reread = json.loads((root / "current.json").read_text())
            return result, existing, now, reread

    def test_a_cloud_reader_error_keeps_the_last_observation(self):
        result, existing, now, _ = self._one_update(clouds=IndexError("corrupt satellite file"))
        self.assertEqual(result["clouds_texture"], existing["clouds_texture"])
        self.assertEqual(result["valid_unix_utc"], int(now.timestamp()))

    def test_optional_sources_fall_back_on_any_error(self):
        result, _, _, _ = self._one_update(aurora=IndexError("x"), aerosol=IndexError("x"), sea_ice=IndexError("x"))
        self.assertEqual(result["aurora_unix_utc"], 0)

    def test_a_corrupt_current_json_is_treated_as_absent(self):
        for broken in ('{"valid_unix', "[]"):
            result, _, now, reread = self._one_update(current=broken)
            self.assertEqual(result["valid_unix_utc"], int(now.timestamp()))
            self.assertIsInstance(reread, dict)

    def _fallback_update(self, failure):
        from datetime import datetime, timezone
        now = datetime(2026, 10, 5, 12, 30, tzinfo=timezone.utc)
        fallback = datetime(2026, 10, 5, 6, tzinfo=timezone.utc)
        index = "\n".join([
            "1:0:d=x:TCDC:entire atmosphere:anl:", "2:100:d=x:CAPE:surface:anl:",
            "3:400:d=x:PRATE:surface:anl:",
            "4:600:d=x:CWAT:entire atmosphere (considered as a single layer):anl:",
            "5:900:d=x:LCDC:low cloud layer:anl:", "6:1000:d=x:TMP:surface:anl:", "7:1200:d=x:TMP:2 m above ground:anl:"])

        def download(url, **_):
            if "/12/atmos/" in url:
                raise failure
            return index.encode()
        with tempfile.TemporaryDirectory() as directory, patch.object(pipeline, "DATA", Path(directory)), \
                patch.object(pipeline, "datetime") as clock, \
                patch.object(pipeline, "download", side_effect=download), \
                patch.object(pipeline, "aurora_field", return_value=(np.zeros((720, 1440), np.uint8), 0)), \
                patch.object(pipeline, "aerosol_field", side_effect=OSError("offline")), \
                patch.object(pipeline, "sea_ice_field", side_effect=OSError("offline")), \
                patch.object(pipeline, "live_clouds", side_effect=OSError("offline")):
            clock.now.return_value = now
            root = Path(directory) / "weather"
            # Two generations of a 12 UTC cycle from an earlier (since
            # withdrawn) publication; current.json points at the newer one.
            for stamp in (1791190000, 1791195000):
                fields = pipeline.preview(root / f"20261005T12-{stamp}", "fields", np.zeros((720, 1440, 3), np.uint8))
            np.save(root / "gfs-low-cloud.npy", np.zeros((720, 1440), np.float16))
            np.save(root / "gfs-skin.npy", np.full((720, 1440), 290.0, np.float32))
            np.save(root / "gfs-fields.npy", np.zeros((720, 1440, 3), np.uint8))
            pipeline.atomic_json(root / "current.json", dict(
                packing_version=4, valid_unix_utc=int(fallback.timestamp()),
                texture=str(root / f"20261005T12-1791195000" / fields["file"]), sha256=fields["sha256"]))
            result = pipeline.weather()
            self.assertEqual(result["valid_unix_utc"], int(fallback.timestamp()))
            self.assertTrue(Path(result["texture"]).is_file())
            # The previous generation stays for a reload in progress; the
            # oldest goes.
            self.assertTrue((root / "20261005T12-1791195000").is_dir())
            self.assertFalse((root / "20261005T12-1791190000").exists())

    def test_corrupt_or_missing_cloud_payload_is_not_retained(self):
        from datetime import datetime, timezone
        now = datetime(2026, 10, 5, 12, tzinfo=timezone.utc)
        with tempfile.TemporaryDirectory() as directory, patch.object(pipeline, "CLOUD_SIZE", (4, 2)):
            root = Path(directory)
            cloud = pipeline.preview(root, "clouds", np.zeros((2, 4, 3), np.uint8))
            existing = dict(packing_version=4, clouds_unix_utc=int(now.timestamp()),
                            clouds_texture=str(root / cloud["file"]), clouds_sha256=cloud["sha256"])
            self.assertTrue(pipeline.retained_cloud_metadata(existing, now))
            (root / cloud["file"]).write_bytes(bytes([1]) * 32)
            self.assertEqual(pipeline.retained_cloud_metadata(existing, now), {})
            (root / cloud["file"]).unlink()
            self.assertEqual(pipeline.retained_cloud_metadata(existing, now), {})

    def test_gmgsi_missing_segments_are_not_cloud(self):
        # A missing satellite segment arrives as 255 (infrared) or 0
        # (visible), not as the -9999 fill value; both must become NaN.
        ir = pipeline.gmgsi_counts(np.array([[-9999.0, 255.0, 253.0, 120.0]]), "LW")
        self.assertTrue(np.isnan(ir[0, 0]) and np.isnan(ir[0, 1]))
        self.assertEqual(list(ir[0, 2:]), [253.0, 120.0])
        vis = pipeline.gmgsi_counts(np.array([[0.0, 1.0, 255.0]]), "VIS")
        self.assertTrue(np.isnan(vis[0, 0]))
        self.assertEqual(list(vis[0, 1:]), [1.0, 255.0])

    def test_a_sector_of_fill_is_dropped_whole_and_isolated_fill_kept(self):
        # 2026-11-03 16 UTC: Himawari north of 15 N was 0 counts, flagged.
        lon = np.linspace(-179.9, 179.9, 720)
        lat = np.linspace(72.0, -72.0, 145)
        data = np.full((lat.size, lon.size), 120.0)
        dqf = np.zeros(data.shape, np.int8)
        himawari = pipeline.gmgsi_sector_of(lon) == len(pipeline.GMGSI_SATELLITES) - 1
        broken = (lat > 15.0)[:, None] & himawari[None, :]
        data[broken], dqf[broken] = 0.0, 10
        # A few saturated hot-desert pixels in Meteosat's sector are real.
        data[70:72, 360:362], dqf[70:72, 360:362] = 0.0, 10
        out, dropped = pipeline.gmgsi_reject_broken_sectors(data.copy(), dqf, lat, lon)
        self.assertEqual(dropped, [len(pipeline.GMGSI_SATELLITES) - 1])
        self.assertTrue(np.isnan(out[:, himawari]).all())
        self.assertTrue(np.isfinite(out[:, ~himawari]).all())
        self.assertEqual(out[70, 360], 0.0)

    def test_a_poisoned_night_composite_is_forgotten(self):
        # Zeros from a broken file, two days relaxed: 31 counts (314 K) at
        # night, which no clear surface reaches. The next night observation
        # replaces it instead of every pixel reading as cloud.
        shape = (2, 3)
        vis_clear = np.full(shape, 0.05, np.float32)
        ir_day = np.full(shape, 70.0, np.float32)
        ir_night = np.array([[31.0, 31.0, 80.0], [31.0, np.nan, 80.0]], np.float32)
        ir = np.array([[95.0, 150.0, 95.0], [np.nan, 92.0, 70.0]], np.float32)
        is_day = np.zeros(shape, bool)
        albedo = np.full(shape, np.nan, np.float32)
        _, _, night = pipeline.relax_clear_sky(vis_clear, ir_day, ir_night, 0.5, albedo, ir, is_day,
                                               np.ones(shape, bool))
        self.assertEqual(night[0, 0], 95.0)        # forgotten, re-observed
        self.assertEqual(night[0, 1], 150.0)       # only what is seen now
        self.assertEqual(night[0, 2], 80.3)        # healthy: relaxed 0.3
        self.assertTrue(np.isnan(night[1, 0]))     # nothing seen: unknown
        self.assertEqual(night[1, 2], 70.0)
        # Warmer than 310 K at night is not clear ground either.
        _, _, night = pipeline.relax_clear_sky(vis_clear, ir_day, ir_night, 0.5, albedo,
                                               np.full(shape, 20.0, np.float32), is_day, np.ones(shape, bool))
        self.assertTrue(np.isnan(night[0, 0]))

    def test_visible_composite_keeps_the_ground_under_a_lasting_deck(self):
        # Two days under a deck the infrared sees: the clear ground (0.08)
        # rises by a fifth of the clear-sky rate, not to the deck (0.5).
        clear = np.array([[0.08, 0.08]], np.float32)
        albedo = np.array([[0.5, 0.5]], np.float32)
        nan = np.full((1, 2), np.nan, np.float32)
        vis, _, _ = pipeline.relax_clear_sky(clear, nan, nan, 48.0, albedo, nan, np.ones((1, 2), bool),
                                             np.array([[False, True]]))
        self.assertAlmostEqual(float(vis[0, 0]), 0.08 + 48 * pipeline.VIS_RELAX_CLOUDY, places=5)
        self.assertAlmostEqual(float(vis[0, 1]), 0.08 + 48 * pipeline.VIS_RELAX_CLEAR, places=5)

    def test_clear_ocean_glint_lies_between_satellite_and_sun(self):
        from datetime import datetime, timezone
        when = datetime(2026, 11, 5, 20, 5, tzinfo=timezone.utc)
        size = (720, 360)
        albedo, tilt = pipeline.clear_ocean_albedo(when, size)
        lat = 90.0 - (np.arange(size[1]) + 0.5) * 180.0 / size[1]
        lon = -180.0 + (np.arange(size[0]) + 0.5) * 360.0 / size[0]
        declination, subsolar = pipeline.solar_position(when)
        # GOES-West (137 W): the specular point lies about midway between
        # the sub-satellite point (0, -137) and the subsolar point.
        sector = pipeline.gmgsi_sector_of(lon) == 0
        row, column = np.unravel_index(np.argmin(np.where(sector[None, :], tilt, 99.0)), tilt.shape)
        subsolar_lon = (np.degrees(subsolar) + 180.0) % 360.0 - 180.0
        self.assertAlmostEqual(lat[row], np.degrees(declination) / 2, delta=3.0)
        self.assertAlmostEqual(lon[column], (subsolar_lon - 137.0) / 2, delta=4.0)
        self.assertLess(tilt[row, column], 1.5)
        self.assertGreater(albedo[row, column], 0.12)
        # Far from the glint, high Sun, near nadir: clear water is ~0.03.
        far = (np.abs(lat[:, None]) < 8) & (np.abs(lon[None, :] + 137.0) < 4) & (tilt > 25)
        if far.any():
            self.assertLess(float(albedo[far].max()), 0.06)

    def test_watch_runs_after_a_suspend_and_for_a_newer_hour(self):
        hour = 1793908800
        self.assertTrue(pipeline.watch_due(hour, None, None, None))
        # Resumed six hours later: the wall clock says the interval passed.
        self.assertTrue(pipeline.watch_due(hour + 6 * 3600, hour, None, hour))
        self.assertTrue(pipeline.watch_due(hour - 60, hour, None, hour))
        # A newer GMGSI hour is fetched without waiting the full interval...
        self.assertTrue(pipeline.watch_due(hour + 900, hour, hour + 3600, hour))
        # ...but not twice in ten minutes, and nothing new means wait.
        self.assertFalse(pipeline.watch_due(hour + 300, hour, hour + 3600, hour))
        self.assertFalse(pipeline.watch_due(hour + 900, hour, hour, hour))
        self.assertFalse(pipeline.watch_due(hour + 900, hour, None, hour))

    def test_the_feed_idles_while_no_live_clouds_are_drawn(self):
        hour, idle = 1_797_800_400, pipeline.WATCH_IDLE_INTERVAL
        # Young clouds on disk are kept, also right after a start or a boot.
        self.assertFalse(pipeline.watch_idle_due(hour + 3600, None, hour))
        self.assertFalse(pipeline.watch_idle_due(hour + idle - 60, hour, hour))
        self.assertTrue(pipeline.watch_idle_due(hour + idle, None, hour))
        self.assertTrue(pipeline.watch_idle_due(hour, None, None))
        # A failed attempt is not repeated at once.
        self.assertFalse(pipeline.watch_idle_due(hour + idle + 60, hour + idle, hour))
        # Back to live after an idle stretch: due at once.
        self.assertTrue(pipeline.watch_due(hour + idle, hour, None, hour))
        # They stay younger than the renderer's limit (vulkan.rs,
        # LIVE_CLOUDS_MAX_AGE_SECONDS: 24 h) with an update's time to spare.
        self.assertLess(idle + pipeline.UPDATE_TIMEOUT + 3600, 24 * 3600)

    def test_the_look_is_read_as_the_renderer_reads_it(self):
        with tempfile.TemporaryDirectory() as directory:
            clean = {"EARTH_NATIVE_DATA_DIR": directory, "EARTH_NATIVE_CLOUD_LOOK": "", "EARTH_NATIVE_CLOUD_LOOK_FILE": ""}
            with patch.dict(os.environ, clean):
                self.assertTrue(pipeline._live_look())
                for name, live in (("unreal", False), ("live", True), ("garbage", True)):
                    Path(directory, "cloud-look").write_text(name)
                    self.assertIs(pipeline._live_look(), live, name)
                Path(directory, "cloud-look").write_text("unreal")
                with patch.dict(os.environ, {"EARTH_NATIVE_CLOUD_LOOK": "live"}):
                    self.assertTrue(pipeline._live_look())
                Path(directory, "cloud-look").write_text("live")
                with patch.dict(os.environ, {"EARTH_NATIVE_CLOUD_LOOK": "max"}):
                    self.assertFalse(pipeline._live_look())

    def test_watch_runs_an_update_only_when_the_look_needs_one(self):
        class Stop(Exception):
            pass
        for live, age, runs in ((True, 60, 1), (False, 60, 0), (False, 13 * 3600, 1)):
            now = 1_797_800_400
            with patch("data_pipeline._live_look", return_value=live), \
                    patch("data_pipeline._observed_clouds_hour", return_value=now - age), \
                    patch("data_pipeline._ground_day", return_value="99999999"), \
                    patch("data_pipeline.time.time", return_value=now), \
                    patch("data_pipeline.time.sleep", side_effect=[None, Stop]), \
                    patch("data_pipeline._gmgsi_newest_hour", return_value=None) as poll, \
                    patch("data_pipeline._network_up", return_value=True), \
                    patch("data_pipeline.subprocess.run", return_value=unittest.mock.Mock(returncode=0)) as run:
                with self.assertRaises(Stop):
                    pipeline._watch_in_children()
            self.assertEqual(run.call_count, runs, (live, age))
            self.assertEqual(poll.called, live)

    def test_broken_cloud_share_grows_with_brightness(self):
        # A field of small cumulus (in-cloud ~0.45) over sea (0.035) at 25 %
        # cover is ~0.10 brighter than clear: about a quarter cloud.
        share = pipeline.cloud_fraction(np.array([0.0, 0.02, 0.104, 0.37, 0.6]))
        self.assertEqual(share[0], 0.0)
        self.assertEqual(share[1], 0.0)
        self.assertAlmostEqual(float(share[2]), 0.24, delta=0.02)
        self.assertEqual(share[3], 1.0)
        self.assertEqual(share[4], 1.0)

    def test_cloud_properties_tell_cirrus_from_cumulus_and_storms(self):
        shape = (4, 8)
        ones = np.ones(shape, np.float32)
        def props(cover, excess, ir, day=1.0):
            vis_cloud = pipeline.cloud_fraction(np.full(shape, excess))
            with patch.object(pipeline, "PROPS_SIZE", (4, 2)):
                out = pipeline.cloud_properties(np.full(shape, cover), np.full(shape, excess), vis_cloud,
                                                np.full(shape, 0.035), np.full(shape, ir), np.full(shape, 65.0),
                                                np.full(shape, day), 0 * ones, ones)
            return 16.0 * out[0, 0, 0] / 255.0, out[0, 0, 1] / 255.0, out[0, 0, 2] / 255.0
        storm = props(1.0, 0.7, 215.0)          # 203 K top, bright: deep convection
        cirrus = props(0.9, 0.04, 160.0)        # 250 K top, barely brighter: a veil
        cumulus = props(0.3, 0.1, 70.0)         # 295 K, a few K colder: low cloud
        self.assertGreater(storm[0], 12.0)
        self.assertGreater(storm[1], 0.9)
        self.assertLess(storm[2], 0.1)
        self.assertGreater(cirrus[0], 6.0)
        self.assertLess(cirrus[1], 0.3)
        self.assertGreater(cirrus[2], 0.5)
        self.assertLess(cumulus[0], 2.0)
        self.assertLess(cumulus[2], 0.05)

    def test_infrared_veil_marks_thin_cold_cloud_by_day_only(self):
        shape = (4, 8)
        ones = np.ones(shape, np.float32)
        def veil(cover, cold_k, day=1.0, fill=0.0, sea=True):
            # counts: 65 is 297.5 K; 10.7 um counts fall 2 per K above 242 K
            ir = 65.0 + 2.0 * cold_k
            vis_cloud = pipeline.cloud_fraction(np.full(shape, 0.02))
            with patch.object(pipeline, "PROPS_SIZE", (4, 2)):
                out = pipeline.cloud_properties(np.full(shape, cover), np.full(shape, 0.02), vis_cloud,
                                                np.full(shape, 0.035), np.full(shape, ir), np.full(shape, 65.0),
                                                np.full(shape, day), fill * ones, ones, np.full(shape, sea))
            return 4.0 * (1.0 - out[1, 0, 3] / 255.0)
        self.assertGreater(veil(0.05, 10.0), 0.7)        # 10 K colder than clear: cirrus
        self.assertLess(veil(0.05, -3.0), 0.02)          # warmer than the reference: none
        self.assertLess(veil(0.05, 10.0, day=0.0), 0.02)  # never by night
        self.assertLess(veil(0.9, 10.0), 0.02)           # the opaque cover draws itself
        self.assertLess(veil(0.05, 10.0, fill=1.0), 0.02)  # nor over the model's fill
        self.assertLess(veil(0.05, 10.0, sea=False), 0.02)  # nor over land

    def test_storm_track_sea_gets_a_thin_veil_floor_from_the_climatology(self):
        shape = (4, 8)
        ones = np.ones(shape, np.float32)
        def veil(climatology, sea=True):
            vis_cloud = pipeline.cloud_fraction(np.full(shape, 0.02))
            with patch.object(pipeline, "PROPS_SIZE", (4, 2)):
                # 10.7 um 3 K warmer than the clear reference: no infrared veil of its own
                out = pipeline.cloud_properties(np.full(shape, 0.05), np.full(shape, 0.02), vis_cloud,
                                                np.full(shape, 0.035), np.full(shape, 59.0), np.full(shape, 65.0),
                                                ones, 0 * ones, ones, np.full(shape, sea),
                                                None if climatology is None else np.full((2, 4), climatology, np.float32))
            return 4.0 * (1.0 - out[1, 0, 3] / 255.0)
        self.assertAlmostEqual(veil(0.98), pipeline.THIN_FLOOR_TAU, delta=0.05)   # Southern Ocean
        self.assertLess(veil(0.7), 0.02)                  # a clear trade sea keeps its sea
        self.assertLess(veil(0.98, sea=False), 0.02)      # land untouched
        self.assertLess(veil(None), 0.02)                 # no climatology installed: as before

    def test_climatology_cloud_fraction_blends_the_nearest_months(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp) / "climate"; folder.mkdir()
            months = np.zeros((12, 2, 4), np.uint8)
            months[10], months[11] = 100, 200            # November, December
            (folder / "clouds-monthly.u8").write_bytes(months.tobytes())
            (folder / "clouds-monthly.json").write_text(json.dumps({"width": 4, "height": 2}))
            from datetime import datetime, timezone
            with patch.object(pipeline, "DATA", Path(tmp)):
                mid_nov = pipeline.climatology_cloud_fraction(datetime(2026, 11, 16, tzinfo=timezone.utc), (4, 2))
                start_dec = pipeline.climatology_cloud_fraction(datetime(2026, 12, 1, tzinfo=timezone.utc), (4, 2))
            self.assertAlmostEqual(float(mid_nov.mean()), 100 / 255, delta=0.02)
            self.assertGreater(float(start_dec.mean()), 130 / 255)
            self.assertLess(float(start_dec.mean()), 170 / 255)
            with patch.object(pipeline, "DATA", Path(tmp) / "none"):
                self.assertIsNone(pipeline.climatology_cloud_fraction(datetime(2026, 11, 16, tzinfo=timezone.utc), (4, 2)))

    def test_old_cloud_noise_is_upgraded_once_with_the_same_red_channel(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(pipeline, "DATA", Path(directory)):
            textures = Path(directory) / "textures"
            textures.mkdir()
            pipeline.atomic_json(Path(directory) / "active.json", {"textures": "textures"})
            old = pipeline.periodic_noise(256)
            pipeline.preview(textures, "tiling-noise", old, "srgb")
            self.assertTrue(pipeline.ensure_cloud_noise())
            self.assertFalse(pipeline.ensure_cloud_noise())
            meta = json.loads((textures / "tiling-noise.bgra.json").read_text())
            self.assertEqual((meta["width"], meta["height"], meta["color_space"]), (2048, 2048, "srgb"))
            bgra = np.fromfile(textures / "tiling-noise.bgra", np.uint8).reshape(2048, 2048, 4)
            # R is the 1024 field tiled 2x2 (the renderer reads it at half its
            # coordinates), and that field the old fractal stretched 4x: its
            # 4x4 means are the old texels.
            quarter = bgra[:1024, :1024, 2]
            for y, x in ((0, 1024), (1024, 0), (1024, 1024)):
                np.testing.assert_array_equal(bgra[y:y + 1024, x:x + 1024, 2], quarter)
            means = quarter.astype(float).reshape(256, 4, 256, 4).mean(axis=(1, 3))
            self.assertGreater(float(np.corrcoef(means.ravel(), old.ravel().astype(float))[0, 1]), 0.99)
            self.assertLess(float(np.abs(means - old).mean()), 4.0)
            self.assertTrue(meta["source_object_path"].endswith(pipeline.CUMULUS_VERSION))
            # The renderer refuses a sidecar with any other field (a "cumulus"
            # key stopped the wallpaper from starting, 2026-11-06).
            renderer_fields = {"layout", "schema_version", "asset", "width", "height", "row_stride_bytes", "payload_bytes",
                               "pixel_format", "color_space", "origin", "source_object_path", "source_width", "source_height",
                               "source_blocks", "filter", "rgb_filter", "mips"}
            self.assertLessEqual(set(meta), renderer_fields)
            # A texture with older cells (no marker: the lognormal cells and the
            # first-generation texture with R tiled 4x4) is replaced once.
            tiled = bgra[:1024, :1024].copy(); tiled[:, :, 2] = np.tile(old, (4, 4))
            pipeline.preview(textures, "tiling-noise", tiled[:, :, 2::-1], "srgb", tiled[:, :, 3])
            self.assertTrue(pipeline.ensure_cloud_noise())
            self.assertFalse(pipeline.ensure_cloud_noise())
            again = np.fromfile(textures / "tiling-noise.bgra", np.uint8).reshape(2048, 2048, 4)
            np.testing.assert_array_equal(again, bgra)

    def test_brightness_temperatures_map_to_gmgsi_counts(self):
        self.assertEqual(list(pipeline.brightness_temperature_counts([330.0, 297.5, 242.0, 203.0])),
                         [0.0, 65.0, 176.0, 215.0])

    def test_bc4_decode_inverts_encode(self):
        rng = np.random.default_rng(3)
        image = np.clip(rng.normal(128, 60, (16, 24)), 0, 255).astype(np.uint8)
        image[:4, :4] = 200     # flat block
        decoded = bcn.decode_bc4(bcn.encode_bc4(image), 24, 16)
        self.assertEqual(decoded.shape, image.shape)
        self.assertLessEqual(int(np.abs(decoded.astype(int) - image).max()), 20)
        self.assertTrue((decoded[:4, :4] == 200).all())

    def test_gmgsi_seams_lie_midway_between_the_satellites(self):
        # The sector boundaries measured in the 2026-10 mosaics.
        longitudes = sorted(column / 10 - 180 for column in pipeline.gmgsi_seams(3600))
        for found, measured in zip(longitudes, [-178.2, -106.1, -37.7, 22.7, 93.1]):
            self.assertAlmostEqual(found, measured, delta=0.15)

    def test_satellites_are_matched_across_a_seam(self):
        # 93 E, 2026-10-02 10:05 UTC: Himawari looks toward the Sun and reads
        # clear sea 0.3 brighter than Meteosat. 1 degree per pixel, so the
        # 20 degree reach is 20 columns.
        height, width = 90, 360
        seam = pipeline.gmgsi_seams(width)[3]
        hazy_east = np.full((height, width), 0.05)
        hazy_east[:, seam:seam + 60] += 0.3
        balanced = pipeline.balance_satellites(hazy_east)
        row = height // 2
        self.assertLess(abs(balanced[row, seam] - balanced[row, seam - 1]), 0.01)
        self.assertAlmostEqual(balanced[row, seam - 5], 0.05)        # the clearer side stays as it is
        self.assertAlmostEqual(balanced[row, seam + 30], 0.35)       # beyond the reach the haze is the satellite's own
        self.assertTrue(np.all(np.diff(balanced[row, seam:seam + 20]) >= 0))   # and returns smoothly
        # The same when the west side is the brighter one.
        hazy_west = np.full((height, width), 0.05)
        hazy_west[:, seam - 60:seam] += 0.3
        balanced = pipeline.balance_satellites(hazy_west)
        self.assertLess(abs(balanced[row, seam] - balanced[row, seam - 1]), 0.01)
        self.assertAlmostEqual(balanced[row, seam + 5], 0.05)
        self.assertAlmostEqual(balanced[row, seam - 30], 0.35)

    def test_the_seam_is_found_where_it_really_is(self):
        # The cut at 93 E sits a pixel east of the satellites' midpoint; the
        # clear column west of it must not be treated as part of the haze.
        height, width = 90, 360
        nominal = pipeline.gmgsi_seams(width)[3]
        field = np.full((height, width), 0.05)
        field[:, nominal + 1:nominal + 61] += 0.3
        balanced = pipeline.balance_satellites(field)
        row = height // 2
        self.assertAlmostEqual(balanced[row, nominal], 0.05)
        self.assertAlmostEqual(balanced[row, nominal - 1], 0.05)
        self.assertLess(abs(balanced[row, nominal + 1] - 0.05), 0.01)

    def test_satellite_balance_ignores_gaps_and_leaves_alone_what_matches(self):
        height, width = 90, 360
        seam = pipeline.gmgsi_seams(width)[3]
        night_east = np.full((height, width), 0.05)
        night_east[:, seam:seam + 60] = np.nan                     # no visible image on one side
        np.testing.assert_array_equal(pipeline.balance_satellites(night_east), night_east)
        noise = np.random.default_rng(3).normal(0.05, 0.02, (720, width))
        self.assertLess(np.abs(pipeline.balance_satellites(noise) - noise).max(), 0.03)
        cloud_on_both_sides = np.full((height, width), 0.05)
        cloud_on_both_sides[20:40, seam - 15:seam + 15] = 0.9      # one cloud straddling the seam
        np.testing.assert_allclose(pipeline.balance_satellites(cloud_on_both_sides), cloud_on_both_sides, atol=1e-9)

    def test_grib_ranges_are_exact_and_all_fields_required(self):
        index = "\n".join([
            "1:0:d=2026090512:TCDC:entire atmosphere:anl:",
            "2:100:d=2026090512:CAPE:surface:anl:",
            "3:400:d=2026090512:PRATE:surface:anl:",
            "4:600:d=2026090512:CWAT:entire atmosphere (considered as a single layer):anl:",
            "5:900:d=2026090512:LCDC:low cloud layer:anl:",
            "6:1000:d=2026090512:TMP:surface:anl:",
            "7:1200:d=2026090512:TMP:2 m above ground:anl:"])
        self.assertEqual(pipeline.select_ranges(index), {"cloud": (0, 99), "cape": (100, 399), "rain": (400, 599),
                                                         "water": (600, 899), "low": (900, 999), "skin": (1000, 1199)})
        with self.assertRaises(ValueError):
            pipeline.select_ranges("\n".join(index.splitlines()[:3]))

    def test_polar_stereographic_matches_osi_saf_grid_corners(self):
        # OSI SAF 10 km grids: the pole is the origin, and on the true-scale
        # parallel (70 deg) the radius is a cos(phi) / sqrt(1 - e^2 sin^2 phi).
        south = "+proj=stere +a=6378273 +b=6356889.44891 +lat_0=-90 +lat_ts=-70 +lon_0=0"
        north = "+proj=stere +a=6378273 +b=6356889.44891 +lat_0=90 +lat_ts=70 +lon_0=-45"
        x, y = pipeline._polar_stereographic(np.array([-90.0]), np.array([0.0]), south)
        self.assertLess(abs(x[0]) + abs(y[0]), 1e-6)
        a, b, phi = 6378.273, 6356.88944891, np.radians(70.0)
        radius = a * np.cos(phi) / np.sqrt(1 - (1 - (b / a) ** 2) * np.sin(phi) ** 2)
        x, y = pipeline._polar_stereographic(np.array([-70.0]), np.array([0.0]), south)
        self.assertAlmostEqual(x[0], 0.0, places=6)
        self.assertAlmostEqual(y[0], radius, places=6)    # south grid: +y toward 0 deg E
        x, y = pipeline._polar_stereographic(np.array([70.0]), np.array([-45.0]), north)
        self.assertAlmostEqual(x[0], 0.0, places=6)
        self.assertAlmostEqual(y[0], -radius, places=6)   # north grid: -y toward lon_0

    def test_storm_preview_oval_is_nightside_and_in_both_hemispheres(self):
        from datetime import datetime, timezone
        oval = pipeline.storm_oval(datetime(2026, 9, 28, 0, 0, tzinfo=timezone.utc), 7) / 255
        lat = 90 - (np.arange(720) + 0.5) * 0.25
        column = lambda lon: oval[:, int((lon + 180) * 4)]
        # Midnight at 0 deg E (UTC 00:00) against noon at 180 deg.
        self.assertGreater(column(0.0)[lat > 0].max(), 2 * column(179.0)[lat > 0].max())
        self.assertGreater(oval[lat < 0].max(), 0.4)
        self.assertEqual(oval[np.abs(lat) < 35].max(), 0)

    def test_storms_move_onto_observed_cold_tops_near_model_instability(self):
        packed = np.zeros((720, 1440, 3), np.uint8)
        packed[340:350, 700:710, 1] = 60          # model instability (CAPE ~940 J/kg)
        convection = np.zeros((720, 1440), np.float32)
        convection[344, 703] = 1.0                # an observed cold top inside it
        convection[100, 100] = 1.0                # one where the model is stable
        steered = pipeline.steer_storms(packed, convection)
        self.assertGreaterEqual(steered[344, 703, 0], 0.8 * 255)
        self.assertGreaterEqual(steered[344, 703, 2], 0.5 * 255)
        self.assertEqual(steered[100, 100].tolist(), [0, 0, 0])
        # A pure function of the raw model: steering twice changes nothing more.
        np.testing.assert_array_equal(pipeline.steer_storms(packed, convection), steered)
        np.testing.assert_array_equal(pipeline.steer_storms(packed, None), packed)

    def test_deep_convection_is_the_coldest_tropical_tops(self):
        lat = 90 - (np.arange(2048) + 0.5) * 180 / 2048
        ir = np.full((2048, 4096), 100.0)
        ir_cold = np.full((2048, 4096), 60.0)
        ir[1000:1010, 2000:2010] = 220.0          # an anvil near the equator
        ir[100:110, 2000:2010] = 220.0            # cold polar air, not a storm
        field = pipeline.deep_convection(ir, ir_cold, lat)
        self.assertEqual(field.shape, (720, 1440))
        self.assertGreater(field[1005 * 720 // 2048, 2005 * 1440 // 4096], 0.5)
        self.assertEqual(field[105 * 720 // 2048, 2005 * 1440 // 4096], 0.0)
        self.assertEqual(field[360, 100], 0.0)

    def test_resize_averages_colour_in_linear_light(self):
        image = Image.fromarray(np.array([[[0, 0, 0], [255, 255, 255]]], np.uint8))
        result = pipeline.resize_rgb(image, (1, 1))
        self.assertTrue(185 <= int(result[0, 0, 0]) <= 190)

    def test_preview_is_bgra_top_left_with_independent_alpha(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            record = pipeline.preview(path, "sample", np.array([[[10, 20, 30]]], np.uint8), alpha=np.array([[42]], np.uint8))
            self.assertEqual((path / record["file"]).read_bytes(), bytes([30, 20, 10, 42]))
            metadata = json.loads((path / "sample.bgra.json").read_text())
            self.assertEqual(metadata["layout"], "equirectangular")
            self.assertEqual(metadata["payload_bytes"], 4)

    def test_failed_atomic_write_preserves_last_good_file(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "active.json"
            pipeline.atomic_bytes(path, b"previous")
            with patch("data_pipeline.os.replace", side_effect=OSError("test failure")):
                with self.assertRaises(OSError):
                    pipeline.atomic_bytes(path, b"incomplete")
            self.assertEqual(path.read_bytes(), b"previous")
            self.assertEqual(list(path.parent.iterdir()), [path])

    def test_range_download_rejects_ignored_range(self):
        response = io.BytesIO(b"abcd")
        response.status = 200
        response.headers = {"Content-Length": "4"}
        with patch("data_pipeline.urlopen", return_value=response):
            with self.assertRaisesRegex(ValueError, "honor"):
                pipeline.download("https://test.invalid/", byte_range=(0, 3))

    @unittest.skipUnless(importlib.util.find_spec("eccodes"), "eccodes is not installed")
    def test_grib_nodes_become_geographic_pixel_centres(self):
        import eccodes
        handle = eccodes.codes_grib_new_from_samples("regular_ll_sfc_grib2")
        try:
            for key, value in {"Ni": 1440, "Nj": 721, "latitudeOfFirstGridPointInDegrees": 90,
                               "longitudeOfFirstGridPointInDegrees": 0, "latitudeOfLastGridPointInDegrees": -90,
                               "longitudeOfLastGridPointInDegrees": 359.75, "iDirectionIncrementInDegrees": 0.25,
                               "jDirectionIncrementInDegrees": 0.25}.items():
                eccodes.codes_set(handle, key, value)
            values = np.broadcast_to(np.arange(1440, dtype=float), (721, 1440))
            eccodes.codes_set_values(handle, values.ravel())
            decoded = pipeline.decode_grib(eccodes.codes_get_message(handle))
            self.assertEqual(decoded.shape, (720, 1440))
            self.assertAlmostEqual(decoded[0, 0], 720.5)
            self.assertAlmostEqual(decoded[0, 720], 0.5)
        finally:
            eccodes.codes_release(handle)

    def test_download_has_an_overall_deadline(self):
        # A server trickling data defeats the per-receive socket timeout.
        class Trickle(io.BytesIO):
            status, headers = 200, {}
            def read1(self, size=-1):
                clock[0] += 20
                return super().read1(1)
        clock = [0.0]
        with patch("data_pipeline.urlopen", side_effect=lambda *_, **__: Trickle(b"x" * 100)), \
                patch("data_pipeline.time.monotonic", side_effect=lambda: clock[0]):
            with self.assertRaises(TimeoutError):
                pipeline.download("https://test.invalid/", deadline_seconds=300)
            clock[0] = 0.0
            self.assertEqual(pipeline.download("https://test.invalid/", deadline_seconds=10_000), b"x" * 100)

    def test_download_still_enforces_its_size_limit(self):
        response = io.BytesIO(b"x" * 3_000_000)
        response.status, response.headers = 200, {}
        with patch("data_pipeline.urlopen", return_value=response):
            with self.assertRaisesRegex(ValueError, "size limit"):
                pipeline.download("https://test.invalid/", limit=2_500_000)

    def test_failed_large_download_leaves_no_partial_file(self):
        class Broken(io.BytesIO):
            def read(self, size=-1):
                if self.tell():
                    raise IncompleteRead(b"", 10)
                return super().read(4)
            read1 = read
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "stars"
            with patch("data_pipeline.urlopen", return_value=Broken(b"abcdefgh")):
                with self.assertRaises(IncompleteRead):
                    pipeline.download_to_file("https://test.invalid/", path)
            self.assertEqual(list(Path(directory).iterdir()), [])

    def test_failed_clear_sky_state_write_leaves_no_partial_file(self):
        from datetime import datetime, timezone
        now = datetime(2026, 10, 5, 12, tzinfo=timezone.utc)
        with tempfile.TemporaryDirectory() as directory, patch.object(pipeline, "DATA", Path(directory)), \
                patch.object(pipeline, "CLOUD_SIZE", (8, 4)), \
                patch.object(pipeline, "gmgsi_latest", return_value=("https://test.invalid/", now)), \
                patch.object(pipeline, "download", return_value=b""), \
                patch.object(pipeline, "gmgsi_equirect", return_value=np.full((4, 8), 100.0)), \
                patch.object(pipeline, "solar_cosine", return_value=np.full((4, 8), 0.5)), \
                patch("data_pipeline.np.savez_compressed", side_effect=OSError("disk full")):
            with self.assertRaises(OSError):
                pipeline.live_clouds(now, np.zeros((2, 4)), np.zeros((2, 4)))
            self.assertEqual(list((Path(directory) / "weather").iterdir()), [])

    def test_watch_survives_a_hung_update(self):
        class Stop(Exception):
            pass
        hung = pipeline.subprocess.TimeoutExpired(["weather"], pipeline.UPDATE_TIMEOUT)
        with patch("data_pipeline.subprocess.run", side_effect=hung) as run, \
                patch("data_pipeline._live_look", return_value=True), \
                patch("data_pipeline._network_up", return_value=True), \
                patch("data_pipeline.time.sleep", side_effect=Stop):
            with self.assertRaises(Stop):
                pipeline._watch_in_children()
        self.assertEqual(run.call_args.kwargs["timeout"], pipeline.UPDATE_TIMEOUT)

    def test_watch_waits_for_the_network(self):
        class Stop(Exception):
            pass
        slept = []
        def sleep(seconds):
            slept.append(seconds)
            if len(slept) == 4:
                raise Stop
        # Up from the third slice on: one update, then, and no later than that.
        with patch("data_pipeline.subprocess.run", return_value=unittest.mock.Mock(returncode=0)) as run, \
                patch("data_pipeline._live_look", return_value=False), \
                patch("data_pipeline._ground_day", return_value="99999999"), \
                patch("data_pipeline._observed_clouds_hour", return_value=None), \
                patch("data_pipeline._network_up", side_effect=[False, False, True]) as up, \
                patch("data_pipeline.time.sleep", side_effect=sleep):
            with self.assertRaises(Stop):
                pipeline._watch_in_children()
        self.assertEqual(run.call_count, 1)
        self.assertEqual(up.call_count, 3)
        with patch("data_pipeline.socket.getaddrinfo", side_effect=pipeline.socket.gaierror(-3, "Temporary failure in name resolution")):
            self.assertFalse(pipeline._network_up())

    def test_the_snow_chart_is_asked_for_once_a_day(self):
        noon = 1_798_200_000        # 2026-12-25 12:00 UTC
        self.assertTrue(pipeline.ground_due(noon, None, ""))
        self.assertTrue(pipeline.ground_due(noon, None, "20261223"))
        self.assertFalse(pipeline.ground_due(noon, None, "20261224"))
        # Not out yet: again in three hours, or after the clock was set back.
        self.assertFalse(pipeline.ground_due(noon, noon - 3600, "20261223"))
        self.assertTrue(pipeline.ground_due(noon, noon - 3 * 3600, "20261223"))
        self.assertTrue(pipeline.ground_due(noon, noon + 60, "20261223"))
        with tempfile.TemporaryDirectory() as directory, patch.dict(os.environ, {"EARTH_NATIVE_DATA_DIR": directory}):
            self.assertEqual(pipeline._ground_day(), "")
            sidecar = Path(directory, "weather", "ground-white.bc4.json")
            sidecar.parent.mkdir()
            sidecar.write_text(json.dumps({"source_object_path": "NOAA-NSIDC-G02156/IMS-1km/20261224"}))
            self.assertEqual(pipeline._ground_day(), "20261224")
            sidecar.write_text("{")
            self.assertEqual(pipeline._ground_day(), "")

    def test_only_the_max_look_draws_the_snow_chart(self):
        class Stop(Exception):
            pass
        now = 1_798_200_000
        for live, commands in ((False, ["ground"]), (True, ["weather"])):
            with patch("data_pipeline._live_look", return_value=live), \
                    patch("data_pipeline._ground_day", return_value="20261223"), \
                    patch("data_pipeline._observed_clouds_hour", return_value=now), \
                    patch("data_pipeline.time.time", return_value=now), \
                    patch("data_pipeline.time.sleep", side_effect=[None, Stop]), \
                    patch("data_pipeline._gmgsi_newest_hour", return_value=None), \
                    patch("data_pipeline._network_up", return_value=True), \
                    patch("data_pipeline.subprocess.run", return_value=unittest.mock.Mock(returncode=0)) as run:
                with self.assertRaises(Stop):
                    pipeline._watch_in_children()
            self.assertEqual([call.args[0][-1] for call in run.call_args_list], commands)

    def test_weather_verify_resumes_the_feed_it_paused(self):
        import weather_verify
        calls = []
        def systemctl(command, **_):
            calls.append(command[2:])
            return unittest.mock.Mock(returncode=0)
        with tempfile.TemporaryDirectory() as directory, \
                patch("weather_verify.subprocess.run", side_effect=systemctl), \
                patch("weather_verify.tempfile.mkdtemp", return_value=directory), \
                patch("weather_verify.run", side_effect=RuntimeError("renderer not running")):
            with self.assertRaises(RuntimeError):
                weather_verify.verify()
            self.assertTrue((Path(directory) / "report.json").is_file())
        self.assertEqual(calls, [["--quiet", "is-active", weather_verify.WEATHER_UNIT],
                                 ["start", weather_verify.WEATHER_UNIT]])

    def test_weather_verify_picks_the_requested_output(self):
        import weather_verify
        frame = {"uniforms": {"nasa_materials": True, "weather_valid_unix_utc": 1}}
        captures = [dict(image=f"/x/{name}.jpg", frame=frame, nonblack_fraction=1.0) for name in ("eDP-1", "DP-2")]
        with tempfile.TemporaryDirectory() as directory, \
                patch("weather_verify.run", return_value=json.dumps({"captures": captures})), \
                patch("weather_verify.shutil.copy2"):
            self.assertEqual(weather_verify.capture("a", Path(directory))["image"], "/x/eDP-1.jpg")
            self.assertEqual(weather_verify.capture("a", Path(directory), "DP-2")["image"], "/x/DP-2.jpg")
            with self.assertRaises(RuntimeError):
                weather_verify.capture("a", Path(directory), "HDMI-A-1")

    def test_naive_ovation_forecast_time_is_utc(self):
        coordinates = [[lon, lat, 0] for lon in range(360) for lat in range(-90, 91)]
        payload = {"coordinates": coordinates, "Forecast Time": "2026-09-05T12:00:00"}
        zone = os.environ.get("TZ")
        os.environ["TZ"] = "Asia/Tokyo"
        time.tzset()
        try:
            with patch("data_pipeline.download", return_value=json.dumps(payload).encode()):
                _, forecast = pipeline.aurora_field()
        finally:
            if zone is None:
                os.environ.pop("TZ")
            else:
                os.environ["TZ"] = zone
            time.tzset()
        self.assertEqual(forecast, 1788609600)   # 2026-09-05 12:00 UTC

    def test_aurora_rejects_invalid_probability(self):
        payload = {"coordinates": [[0, 0, 101]] * 64000, "Forecast Time": "2026-09-05T12:00:00Z"}
        with patch("data_pipeline.download", return_value=json.dumps(payload).encode()):
            with self.assertRaisesRegex(ValueError, "out of range"):
                pipeline.aurora_field()

    def test_block_compression_round_trips_and_mips_tile_whole_blocks(self):
        rng = np.random.default_rng(1)
        gray = np.clip(np.linspace(0, 255, 64)[None, :] + rng.normal(0, 4, (32, 64)), 0, 255).astype(np.uint8)
        blocks = np.frombuffer(bcn.encode_bc4(gray), dtype=np.uint8).reshape(-1, 8).astype(np.int64)
        e0, e1 = blocks[:, 0], blocks[:, 1]
        bits = sum(blocks[:, 2 + i] << (8 * i) for i in range(6))
        index = np.stack([(bits >> (3 * t)) & 7 for t in range(16)], axis=1)
        weights = np.array([0, 7, 1, 2, 3, 4, 5, 6])
        palette = ((7 - weights)[None] * e0[:, None] + weights[None] * e1[:, None]) / 7
        decoded = np.take_along_axis(palette, index, 1).reshape(8, 16, 4, 4).transpose(0, 2, 1, 3).reshape(32, 64)
        self.assertLess(np.abs(decoded - gray).max(), 6)
        rgba = rng.integers(0, 256, (16, 32, 4), dtype=np.uint8)
        payload, mips = bcn.encode_mipped(rgba, "bc3", [0, 1, 2])
        self.assertEqual([(m["width"], m["height"]) for m in mips], [(32, 16), (16, 8), (8, 4)])
        self.assertEqual(len(payload), sum(m["width"] * m["height"] for m in mips))
        self.assertEqual([m["byte_offset"] for m in mips], [0, 512, 640])

    def test_polar_rows_are_low_passed_to_equatorial_ground_resolution(self):
        image = np.zeros((8, 16), dtype=np.uint8)
        image[:, ::2] = 255
        out = pipeline.polar_resample(image)
        # Rows 3/4 straddle the equator (cos ~ 1): untouched.
        np.testing.assert_array_equal(out[3:5], image[3:5])
        # The polar rows lose the single-texel pattern that turns into streaks.
        self.assertLess(out[0].max() - out[0].min(), 60)
        self.assertEqual(out.shape, image.shape)



class CloudVeilTests(unittest.TestCase):
    @staticmethod
    def forward(lat, lon, origin, a=6378137.0, b=6356752.31414, height=35786023.0):
        """GOES-R PUG lat/lon -> fixed-grid scan angles (the inverse of the module's)."""
        H = height + a
        e2 = 1 - (b * b) / (a * a)
        phi, lam = np.radians(lat), np.radians(lon - origin)
        pc = np.arctan((b * b) / (a * a) * np.tan(phi))
        rc = b / np.sqrt(1 - e2 * np.cos(pc) ** 2)
        sx = H - rc * np.cos(pc) * np.cos(lam)
        sy = -rc * np.cos(pc) * np.sin(lam)
        sz = rc * np.sin(pc)
        return np.arcsin(-sy / np.sqrt(sx * sx + sy * sy + sz * sz)), np.arctan(sz / sx)

    def test_fixed_grid_inverts_the_goes_projection(self):
        for lat, lon in ((0.0, -75.0), (30.9, -71.0), (-2.1, -98.1), (45.0, -120.0), (-55.0, -40.0)):
            x, y = self.forward(lat, lon, -75.0)
            la, lo = cloud_veil.fixed_grid_latlon(np.array([x]), np.array([y]), -75.0)
            self.assertAlmostEqual(float(la[0, 0]), lat, places=4)
            self.assertAlmostEqual(float(lo[0, 0]), lon, places=4)
        la, lo = cloud_veil.fixed_grid_latlon(np.array([0.2]), np.array([0.2]), -75.0)
        self.assertTrue(np.isnan(la[0, 0]) and np.isnan(lo[0, 0]))   # off the disk

    def test_fixed_grid_matches_the_product_user_guide_example(self):
        # GOES-R PUG volume 4, 4.2.8.1: x -0.024052, y 0.095340 rad from 75 W.
        la, lo = cloud_veil.fixed_grid_latlon(np.array([-0.024052]), np.array([0.095340]), -75.0)
        self.assertAlmostEqual(float(la[0, 0]), 33.846162, places=3)
        self.assertAlmostEqual(float(lo[0, 0]), -84.690932, places=3)

    def test_alpha_keeps_old_properties_veil_free(self):
        self.assertEqual(cloud_veil.to_alpha(np.array([0.0]))[0], 255)
        self.assertEqual(cloud_veil.to_alpha(np.array([1.0]))[0], 0)
        self.assertEqual(cloud_veil.to_alpha(np.array([2.0]))[0], 0)

    def run_patch(self, lats, lons, cod, origin, when, size=(3600, 1800)):
        from datetime import datetime, timezone
        x, y = self.forward(lats, lons, origin)
        fake = (x[0], y[:, 0], cod, origin)
        with patch.object(cloud_veil, "_scan_key", side_effect=[("k", when), (None, None)]), \
             patch.object(cloud_veil, "_get", return_value=b""), patch.object(cloud_veil, "_read", return_value=fake), \
             patch.object(cloud_veil, "SATELLITES", (("GOES-T", "bucket", origin), ("none", "bucket", 0.0))):
            return cloud_veil.build(when, size, log=lambda m: None)

    def test_thin_pixels_make_the_veil_and_thick_ones_do_not(self):
        from datetime import datetime, timezone
        # 0.1 degree cells; pixels kept off the cell edges. Row lat 0.03:
        # thin at -75.07 (alone), thin at -74.97 with thick at -74.93 (one
        # cell); row -0.03: thin alone, then a missing pixel with a thick one.
        lats = np.array([[0.03, 0.03, 0.03], [-0.03, -0.03, -0.03]])
        lons = np.array([[-75.07, -74.97, -74.93]] * 2)
        cod = np.array([[1.0, 1.0, 12.0], [1.0, np.nan, 12.0]], np.float32)
        veil, share = self.run_patch(lats, lons, cod, -75.0, datetime(2026, 9, 28, 16, tzinfo=timezone.utc))
        tau = veil * cloud_veil.TAU_MAX
        self.assertAlmostEqual(float(tau[899, 1049]), 1.0, places=5)   # thin alone
        self.assertAlmostEqual(float(tau[899, 1050]), 0.5, places=5)   # thin + thick (counts 0)
        self.assertAlmostEqual(float(tau[900, 1049]), 1.0, places=5)
        self.assertEqual(float(tau[900, 1050]), 0.0)                   # NaN ignored, thick 0
        self.assertEqual(int((tau > 0).sum()), 3)
        self.assertAlmostEqual(share, 4 / (3600 * 1800), places=12)

    def test_pixels_west_of_the_antimeridian_wrap_to_their_cell(self):
        from datetime import datetime, timezone
        # GOES-18 sees 175 E as longitude -185 in its own frame.
        veil, _ = self.run_patch(np.array([[0.03]]), np.array([[-184.97]]), np.array([[2.0]], np.float32),
                                 -137.2, datetime(2026, 9, 28, 0, tzinfo=timezone.utc))
        cells = np.argwhere(veil > 0)
        self.assertEqual(cells.tolist(), [[899, 3550]])                # 175.03 E

    def test_night_pixels_make_no_veil(self):
        from datetime import datetime, timezone
        # 01 h local time at 75 W: CODF's night retrieval is not a veil.
        veil, share = self.run_patch(np.array([[0.03]]), np.array([[-75.07]]), np.array([[1.0]], np.float32),
                                     -75.0, datetime(2026, 9, 28, 6, tzinfo=timezone.utc))
        self.assertEqual(float(veil.max()), 0.0)
        self.assertEqual(share, 0.0)

    def test_no_satellite_is_no_veil(self):
        from datetime import datetime, timezone
        with patch.object(cloud_veil, "_scan_key", return_value=(None, None)):
            veil, share = cloud_veil.build(datetime(2026, 9, 28, 16, tzinfo=timezone.utc), (64, 32), log=lambda m: None)
        self.assertEqual(share, 0.0)
        self.assertEqual(float(veil.max()), 0.0)


class CloudWindTests(unittest.TestCase):
    @staticmethod
    def _gfs(value):
        """Fake GFS download/decode: value(level_index, is_v) -> 720x1440 field."""
        keys = [(var, level) for level, _ in cloud_wind.LEVELS for var in ("UGRD", "VGRD")]
        def download(url, limit=None, byte_range=None):
            if url.endswith(".idx"):
                rows = [f"{n + 1}:{n * 100}:d=2026092812:{var}:{level}:3 hour fcst:" for n, (var, level) in enumerate(keys)]
                return "\n".join(rows + [f"{len(rows) + 1}:{len(rows) * 100}:d=2026092812:TMP:surface:3 hour fcst:"]).encode()
            return str(byte_range[0] // 100).encode()
        def decode(payload, valid):
            level, is_v = divmod(int(payload.decode()), 2)
            return value(level, is_v)
        return download, decode

    def test_wind_is_taken_at_the_cloud_top(self):
        from datetime import datetime, timezone
        # u = 10, 20, 30, 40 m/s and v = -5 at 850, 700, 500, 300 hPa.
        download, decode = self._gfs(lambda level, is_v: np.full((720, 1440), -5.0 if is_v else 10.0 * (level + 1)))
        top = np.array([[1.0, 3.0, 4.3, 9.2, 14.0]], np.float32)
        u, v, valid = cloud_wind.build(datetime(2026, 9, 28, 12, tzinfo=timezone.utc), datetime(2026, 9, 28, 16, 5, tzinfo=timezone.utc),
                                       top, download, decode)
        self.assertEqual(valid, datetime(2026, 9, 28, 15, tzinfo=timezone.utc))   # nearest 3-hourly forecast
        np.testing.assert_allclose(u[0], [10.0, 20.0, 25.0, 40.0, 40.0], atol=1e-4)  # clamped below and above, interpolated
        np.testing.assert_allclose(v[0], -5.0, atol=1e-4)

    def test_wind_download_retries_resets_but_not_missing_files(self):
        from datetime import datetime, timezone
        from urllib.error import HTTPError
        download, decode = self._gfs(lambda level, is_v: np.full((720, 1440), 7.0))
        calls = []
        def flaky(url, **kwargs):
            calls.append(url)
            if len(calls) in (1, 3):
                raise ConnectionResetError(104, "Connection reset by peer")
            return download(url, **kwargs)
        when = datetime(2026, 9, 28, 12, tzinfo=timezone.utc)
        with patch.object(cloud_wind.time, "sleep") as sleep:
            u, _, _ = cloud_wind.build(when, when, np.full((2, 4), 1.5, np.float32), flaky, decode)
            np.testing.assert_allclose(u, 7.0, atol=1e-4)
            self.assertEqual(len(calls), 11)                       # idx + 8 fields + 2 retries
            self.assertEqual(sleep.call_count, 2)
            def missing(url, **kwargs):
                calls.append(url)
                raise HTTPError(url, 404, "Not Found", {}, None)
            calls.clear()
            with self.assertRaises(HTTPError):
                cloud_wind.build(when, when, np.full((2, 4), 1.5, np.float32), missing, decode)
            self.assertEqual(len(calls), 1)
            # A server where every request times out three times and then
            # answers would take 9 x 89 s; the job gives up at the budget.
            clock, tries = [0.0], {}
            def slow(url, **kwargs):
                key = (url, str(kwargs.get("byte_range")))
                tries[key] = tries.get(key, 0) + 1
                clock[0] += 25.0                                    # a socket timeout, or the answer
                if tries[key] < 4:
                    raise TimeoutError("timed out")
                return download(url, **kwargs)
            sleep.side_effect = lambda seconds: clock.__setitem__(0, clock[0] + seconds)
            with patch.object(cloud_wind.time, "monotonic", side_effect=lambda: clock[0]):
                with self.assertRaisesRegex(TimeoutError, "time budget"):
                    cloud_wind.build(when, when, np.full((2, 4), 1.5, np.float32), slow, decode)
            self.assertLessEqual(clock[0], cloud_wind.FETCH_BUDGET_SECONDS + 25.0)
            self.assertLess(sum(tries.values()), 9)                 # 4 for the idx, 2 for the first field

    def test_wind_is_smoothed_by_cover(self):
        from datetime import datetime, timezone
        # 850 hPa wind 20 m/s east on the west half of the map, 0 on the east.
        def value(level, is_v):
            field = np.zeros((720, 1440))
            if not is_v:
                field[:, :720] = 20.0
            return field
        download, decode = self._gfs(value)
        top = np.full((1024, 2048), 1.5, np.float32)
        cover = np.zeros_like(top)
        cover[:, 1000:1024] = 1.0                  # a cloud bank on the west side of the step
        when = datetime(2026, 9, 28, 12, tzinfo=timezone.utc)
        u, v, _ = cloud_wind.build(when, when, top, download, decode, cover=cover)
        np.testing.assert_allclose(u[:, 400], 20.0, atol=1e-3)     # far from the step: unchanged
        np.testing.assert_allclose(u[:, 1600], 0.0, atol=1e-3)
        np.testing.assert_allclose(v, 0.0, atol=1e-3)
        # Clear cells just east of the bank move mostly with it (unweighted,
        # they would take the clear air's calm: ~2 m/s six cells past the step).
        self.assertGreater(float(u[512, 1030]), 10.0)
        plain, _, _ = cloud_wind.build(when, when, top, download, decode)
        self.assertLess(float(plain[512, 1030]), 4.0)
        self.assertLess(float(u[512, 1050]), 1.0)                  # ~100 km on: the clear air again

    def test_warp_carries_texels_downwind_and_wraps(self):
        field = np.zeros((2048, 4096, 2), np.uint8)
        field[1024, 100] = (200, 7)
        field[1024, 4093] = (90, 3)
        u = np.full((8, 16), 20.0, np.float32)     # any wind grid
        v = np.full((8, 16), 10.0, np.float32)
        moved = cloud_wind.warp(field, u, v, 3600.0, linear=False)
        # 72 km east = 7.4 texels of 9.78 km at the equator; 36 km north = 3.7 rows.
        self.assertEqual(tuple(moved[1020, 107]), (200, 7))
        self.assertEqual(tuple(moved[1020, 4]), (90, 3))          # across the antimeridian
        self.assertEqual(int((moved[..., 0] > 0).sum()), 2)        # nothing smeared, zeros stay zero
        self.assertIs(cloud_wind.warp(field, u, v, 0.0), field)

    def test_linear_warp_keeps_sub_texel_motion_and_scales_with_latitude(self):
        height, width = 1024, 2048                  # 19.5 km texels
        cols = np.arange(width, dtype=np.float32)
        ramp = np.tile(np.sin(2 * np.pi * cols / width * 8)[None, :], (height, 1)).astype(np.float32)
        u = np.full((4, 8), 10.0, np.float32)
        v = np.zeros((4, 8), np.float32)
        seconds = 3600.0                            # 36 km east
        moved = cloud_wind.warp(ramp, u, v, seconds)
        for row, lat in ((512, 0.0), (171, 60.0)):
            lat_row = 90.0 - (row + 0.5) * 180.0 / height
            shift = 36e3 / (2 * np.pi * cloud_wind.EARTH_RADIUS_M * np.cos(np.radians(lat_row))) * width
            expected = np.sin(2 * np.pi * (cols - shift) / width * 8)
            np.testing.assert_allclose(moved[row], expected, atol=2e-3)   # 1.85 texels at the equator, 3.7 at 60 N
        self.assertAlmostEqual(lat_row, 60.0, delta=0.2)          # row 171: 59.85 N
        # Northward wind takes the field north: a front at row 600 is found 1.85 rows up.
        front = np.zeros((height, width), np.uint8)
        front[600:] = 200
        north = cloud_wind.warp(front, np.zeros((4, 8), np.float32), np.full((4, 8), 10.0, np.float32), seconds)
        self.assertEqual(int(north[597, 0]), 0)
        self.assertEqual(int(north[599, 0]), 200)
        self.assertTrue(0 < int(north[598, 0]) < 200)             # the sub-texel edge, rounded to uint8

    def test_warp_samples_the_wind_right_in_every_row_block(self):
        # 4096 wide: 512 rows a block. The wind turns from east (north half)
        # to west (south half); every block must read its own rows' wind.
        height, width = 2048, 4096
        cols = np.arange(width, dtype=np.float32)
        ramp = np.tile(np.sin(2 * np.pi * cols / width * 4)[None, :], (height, 1)).astype(np.float32)
        u = np.where(np.arange(16)[:, None] < 8, 10.0, -10.0) * np.ones((16, 32), np.float32)
        v = np.zeros((16, 32), np.float32)
        for linear in (True, False):
            moved = cloud_wind.warp(ramp, u.astype(np.float32), v, 3600.0, linear=linear)
            for row in (100, 700, 1300, 1900):                      # one row in each block
                lat = 90.0 - (row + 0.5) * 180.0 / height
                shift = 36e3 * np.sign(1023.5 - row) / (2 * np.pi * cloud_wind.EARTH_RADIUS_M * np.cos(np.radians(lat))) * width
                expected = np.sin(2 * np.pi * (cols - (shift if linear else np.round(shift))) / width * 4)
                np.testing.assert_allclose(moved[row], expected, atol=4e-3 if linear else 7e-3, err_msg=f"row {row} linear {linear}")

    def test_carry_is_to_the_middle_of_the_half_hour_shown_and_capped(self):
        self.assertEqual(cloud_wind.seconds_to_carry(1000, 1000 + 49 * 60), 64 * 60)
        self.assertEqual(cloud_wind.seconds_to_carry(1000, 1000 + 5 * 3600), 2 * 3600)
        self.assertEqual(cloud_wind.seconds_to_carry(1000, 0), 0.0)

    def test_weather_job_carries_cover_properties_storms_and_structure_together(self):
        from datetime import datetime, timezone
        now = datetime(2026, 10, 5, 12, 0, tzinfo=timezone.utc)
        observed = int(now.timestamp()) - 45 * 60                  # carried 60 minutes
        clouds = np.zeros((512, 1024, 4), np.uint8)
        clouds[246:266, 100:120] = (255, 77, 50, 60)               # cover, sea ice, aerosol
        props = np.zeros((256, 512, 4), np.uint8)
        props[118:138, 40:60] = (30, 40, 50, 60)
        alpha = np.full((256, 512), 255, np.uint8)
        alpha[118:138, 40:60] = 10
        convection = np.zeros((720, 1440), np.float32)
        convection[350:370, 130:150] = 1.0
        wind = lambda *args, **kwargs: (np.full((256, 512), 50.0, np.float32), np.zeros((256, 512), np.float32), now)
        centre = lambda row: float((row * np.arange(row.size)).sum() / row.sum())
        with patch.object(cloud_wind, "build", side_effect=wind):
            c, p, a, storms, carry, seconds = pipeline.carry_clouds(clouds, props, alpha, convection, now, observed, now)
            self.assertEqual(seconds, 3600)
            # 180 km east at the equator: 4.6 cells of 39 km, 2.3 of 78 km, 6.5 of 28 km.
            self.assertAlmostEqual(centre(c[256, :, 0].astype(float)) - 109.5, 4.6, delta=0.1)
            self.assertTrue(np.all(c[256, 106:123, 0] == 255))
            self.assertTrue(np.all(c[256, 100:104, 0] == 0))
            np.testing.assert_array_equal(c[..., 1:], clouds[..., 1:])   # sea ice and aerosol stay put
            self.assertAlmostEqual(centre(p[128, :, 0].astype(float)) - 49.5, 2.3, delta=0.1)
            self.assertAlmostEqual(centre(255.0 - a[128].astype(float)) - 49.5, 2.3, delta=0.1)
            self.assertAlmostEqual(centre(storms[360].astype(float)) - 139.5, 6.5, delta=0.1)
            detail = np.zeros((1024, 2048), np.uint8)
            detail[512, 200] = 99
            moved = carry(detail)                                   # nearest texel: 9.2 cells of 19.5 km
            self.assertEqual(int(moved[512, 209]), 99)
            self.assertEqual(int((moved > 0).sum()), 1)
            # Without sea ice, G is the cloud-top coldness and moves with the cover.
            c, *_ = pipeline.carry_clouds(clouds, props, alpha, None, now, observed, now, cloud_g=True)
            self.assertAlmostEqual(centre(c[256, :, 1].astype(float)) - 109.5, 4.6, delta=0.1)
            self.assertTrue(np.all(c[256, 106:123, 1] == 77))
            # A cover observed after the half hour it serves is left alone.
            same = pipeline.carry_clouds(clouds, props, alpha, None, now, int(now.timestamp()) + 3600, now)
            self.assertIs(same[0], clouds)
            self.assertIsNone(same[4])
        self.assertEqual(int(clouds[256, 121, 0]), 0)               # the input is not modified



class SnowCoverTests(unittest.TestCase):
    def test_projection_puts_known_places_on_the_ims_grid(self):
        import snow_cover as sc
        for lat, lon in ((90.0, 0.0), (60.0, -80.0)):
            x, y = sc._xy(np.radians(lat), np.radians(lon))
            col, row = (x - sc.ORIGIN) / sc.CELL_M, (-sc.ORIGIN - y) / sc.CELL_M
            self.assertTrue(0 <= col < sc.N and 0 <= row < sc.N)
        x, y = sc._xy(np.radians(90.0), np.radians(10.0))
        self.assertAlmostEqual(float(x), 0.0, places=3); self.assertAlmostEqual(float(y), 0.0, places=3)
        # the straight-down meridian (80 W) runs toward +row below the pole
        x, y = sc._xy(np.radians(60.0), np.radians(-80.0))
        self.assertAlmostEqual(float(x), 0.0, places=3); self.assertLess(float(y), 0.0)

    def test_shares_of_land_and_water(self):
        import snow_cover as sc
        grid = np.full((sc.N, sc.N), 2, np.uint8)            # snow-free land
        grid[: sc.N // 2] = 4                                # northern rows of the grid: snow
        out = sc.from_grid(grid)
        self.assertEqual(out.shape, (sc.SIZE[1], sc.SIZE[0], 4))
        self.assertTrue((out[..., 3] == 255).all())
        self.assertEqual(int(out[sc.SIZE[1] // 2 + 10, 0, 0]), 0)    # southern hemisphere: nothing
        self.assertGreater(int(out[..., 0].max()), 250); self.assertEqual(int(out[..., 1].max()), 0)
        grid[:] = 3                                          # all ice-covered water
        self.assertGreater(int(sc.from_grid(grid)[5, 100, 1]), 250)


class GroundWhiteTests(unittest.TestCase):
    """The max look's snow map, on a chart of 16 km cells instead of 1 km."""

    def setUp(self):
        import snow_cover
        self.sc = snow_cover
        smaller = patch.multiple(snow_cover, N=1536, CELL_M=16000.0, WHITE_SIZE=640)
        smaller.start(); self.addCleanup(smaller.stop)

    def chart(self, lat, lon, reach_km=300.0, inside=4, outside=2):
        """A chart of `outside` with `inside` around a place."""
        at = (np.arange(self.sc.N) + 0.5) * self.sc.CELL_M + self.sc.ORIGIN
        x, y = self.sc._xy(np.radians(lat), np.radians(lon))
        near = np.hypot(at[None, :] - x, -at[:, None] - y) < reach_km * 1000.0
        return np.where(near, inside, outside).astype(np.uint8)

    def texel(self, lat, lon):
        """Where the shader looks for a place (unreal_white in unreal_earth.glsl)."""
        lat, lon = np.radians(lat), np.radians(lon)
        out = np.cos(lat) / np.sqrt(1.0 + np.sin(lat)) / self.sc.white_reach()
        return (int((0.5 - 0.5 * np.sin(lon) * out) * self.sc.WHITE_SIZE),
                int((0.5 + 0.5 * np.cos(lon) * out) * self.sc.WHITE_SIZE))

    def tile(self, values):
        from PIL import Image
        image = Image.fromarray(np.broadcast_to(np.uint8(values), (512, 512)).copy(), "L").convert("P")
        image.putdata(np.broadcast_to(np.uint8(values), (512, 512)).ravel().tolist())
        out = io.BytesIO(); image.save(out, "PNG")
        return out.getvalue()

    def test_snow_lies_where_the_shader_reads_it(self):
        for lat, lon in ((46.8, 10.5), (39.0, -106.0), (68.0, 160.0), (36.0, 90.0)):
            white = self.sc.white_map(self.chart(lat, lon))
            self.assertEqual(int(white[self.texel(lat, lon)]), 255, (lat, lon))
            self.assertEqual(int(white[self.texel(lat, -lon)]), 0, (lat, -lon))
        self.assertGreater(int(self.sc.white_map(self.chart(88.0, 0.0, inside=3, outside=1))[self.texel(88.0, 0.0)]), 250)

    def test_a_lone_snow_line_frays_and_valleys_keep_theirs(self):
        land = np.full((96, 96), 4, np.uint8)
        none = np.zeros_like(land)
        plain = none.copy(); plain[:, 48:] = 4
        white = self.sc.frayed(plain, land, none)
        self.assertEqual(float(white[48, 30]), 0.0); self.assertAlmostEqual(float(white[48, 66]), 1.0, places=5)
        self.assertTrue(0.3 < float(white[48, 46]) < 0.6 and 0.05 < float(white[48, 44]) < 0.3)
        valleys = np.where(np.arange(96) % 6 < 3, 4, 0).astype(np.uint8) * np.ones((96, 1), np.uint8)
        np.testing.assert_allclose(self.sc.frayed(valleys, land, none)[20:-20, 20:-20], valleys[20:-20, 20:-20] / 4.0, atol=0.08)
        # Water next to snow: half white, less than the shader takes for ice.
        shore = land.copy(); shore[:, 48:] = 0
        white = self.sc.frayed(shore, shore, none)
        self.assertAlmostEqual(float(white[48, 40]), 1.0, places=5); self.assertLessEqual(float(white[48, 50]), 0.5)
        self.assertEqual(float(self.sc.frayed(none, none, land).min()), 1.0)

    def test_water_says_how_close_the_ice_around_it_lies(self):
        def out_from(chart, lat, lon, reach_km):
            """The map southward from a place: beyond `reach_km` + 60, and all of it."""
            white, home = self.sc.white_map(chart), np.array(self.sc._xy(np.radians(lat), np.radians(lon)))
            line = [(np.hypot(*(np.array(self.sc._xy(np.radians(at), np.radians(lon))) - home)) / 1000.0, int(white[self.texel(at, lon)]))
                    for at in np.arange(lat, lat - 25.0, -0.1)]
            return [value for far, value in line if far > reach_km + 60.0], [value for _, value in line]
        _, pack = out_from(self.chart(85.0, -20.0, 1000.0, inside=3, outside=1), 85.0, -20.0, 1000.0)
        self.assertEqual((pack[0], pack[-1]), (255, 0))
        self.assertEqual(pack, sorted(pack, reverse=True))
        self.assertTrue(all(value == 0 or value >= 128 for value in pack), "no water between ice and none")
        self.assertGreater(len({value for value in pack if 140 < value < 245}), 4, "the pack opens over many cells")
        # Beside snow the sea may be half white, and is never ice.
        sea, _ = out_from(self.chart(70.0, -100.0, 1000.0, inside=4, outside=1), 70.0, -100.0, 1000.0)
        self.assertTrue(60 < max(sea) < 128, max(sea))

    def test_a_clear_view_counts_only_under_its_own_days_chart(self):
        from datetime import date
        sc, asked = self.sc, []
        grid, bare = self.chart(46.8, 10.5), np.full((sc.N, sc.N), 2, np.uint8)
        views = {"2026-12-20": 40, "2026-12-21": 0, "2026-12-22": 105, "2026-12-23": 105}
        def download(url, **_limits):
            asked.append(url)
            day = url.split("/default/")[1][:10]
            if day not in views:
                raise OSError("not made yet")
            return self.tile(views[day])
        def chart(day, _download):
            return bare if day == date(2026, 12, 21) else grid
        row = int((90.0 - 46.8) / 9.0 * 512) - 512
        col = int((180.0 + 10.5) / 9.0 * 512)
        with tempfile.TemporaryDirectory() as folder, patch.object(sc, "_chart", chart):
            # Seen at 40 % on the 20th; bare on the 21st, when the chart had no
            # snow there either; cloud since.
            value, age = sc.last_seen(grid, date(2026, 12, 23), download, folder)
            self.assertEqual((int(value[row, col]), int(age[row, col])), (sc.SEEN_BARE, 2))
            self.assertEqual(int(value[row, 0]), 255)                    # no snow there: not asked for
            first = len(asked)
            sc.last_seen(grid, date(2026, 12, 23), download, folder)     # nothing new that day
            self.assertEqual(len(asked), first)
            views["2026-12-24"] = 60
            value, age = sc.last_seen(grid, date(2026, 12, 24), download, folder)
            self.assertEqual((int(value[row, col]), int(age[row, col])), (60, 0))
            self.assertTrue(all("2026-12-24" in url for url in asked[first:]))
            value, age = sc.last_seen(grid, date(2026, 12, 28), download, folder)
            self.assertEqual((int(value[row, col]), int(age[row, col])), (60, 4))     # no tiles since: it ages
            # Those days are asked for again: they may only have been late.
            views["2026-12-27"] = 70
            value, age = sc.last_seen(grid, date(2026, 12, 28), download, folder)
            self.assertEqual((int(value[row, col]), int(age[row, col])), (70, 1))
            # A file that a crash cut to nothing: from the start, not never.
            (Path(folder) / sc.SEEN_FILE).write_bytes(b"")
            value, age = sc.last_seen(grid, date(2026, 12, 28), download, folder)
            self.assertEqual((int(value[row, col]), int(age[row, col])), (70, 1))

    def test_a_first_run_that_is_stopped_goes_on_where_it_was(self):
        from datetime import date
        sc, grid = self.sc, self.chart(46.8, 10.5)
        def until(last):
            def download(url, **_limits):
                day = url.split("/default/")[1][:10]
                if day > last:
                    raise SystemExit            # (the time limit)
                asked.add(day)
                return self.tile(int(day[-2:]))
            return download
        row = int((90.0 - 46.8) / 9.0 * 512) - 512
        col = int((180.0 + 10.5) / 9.0 * 512)
        with tempfile.TemporaryDirectory() as folder, patch.object(sc, "_chart", lambda *_: grid):
            asked = set()
            with self.assertRaises(SystemExit):
                sc.last_seen(grid, date(2026, 12, 23), until("2026-12-21"), folder)
            self.assertEqual(max(asked), "2026-12-21")
            asked = set()
            value, age = sc.last_seen(grid, date(2026, 12, 23), until("2026-12-23"), folder)
            self.assertEqual(asked, {"2026-12-22", "2026-12-23"})
            self.assertEqual((int(value[row, col]), int(age[row, col])), (23, 0))

    def test_a_chart_is_unpacked_once(self):
        import gzip
        content = b"II*\0" + bytes(range(256)) * 200_000
        mapped = self.sc._unpacked(gzip.compress(content, 1))
        self.assertEqual(bytes(mapped[:]), content)
        with self.assertRaises(Exception):                               # cut short
            self.sc._unpacked(gzip.compress(content, 1)[:-9])

    def test_trust_in_a_view_fades_and_gaps_take_their_surroundings(self):
        sc = self.sc
        value = np.uint8([0, 40, 100, 255, sc.SEEN_BARE, sc.SEEN_BARE])
        share, trust = sc.seen_share(value, np.uint8([0] * 6), np.array([1, 1, 1, 1, 1, 0], bool))
        np.testing.assert_allclose(share, [0.0, 0.57, 1.0, 0.0, 0.0, 0.0], atol=0.001)
        np.testing.assert_allclose(trust, [1, 1, 1, 0, 0, 1])
        ages = [int(100 * t) for t in sc.seen_share(np.uint8([40] * 4), np.uint8([3, 6, 9, 30]), np.ones(4, bool))[1]]
        self.assertEqual(ages, [100, 50, 0, 0])
        share, trust = np.zeros((2, 160, 160), np.float32)
        share[:80], trust[:80] = 0.5, 1.0
        cover = sc.snow_share(share, trust)
        self.assertAlmostEqual(float(cover[40, 80]), 0.5, places=3)      # seen
        self.assertAlmostEqual(float(cover[84, 80]), 0.5, places=2)      # unseen beside it
        self.assertAlmostEqual(float(cover[150, 80]), 1.0, places=3)     # nothing seen around

    def test_the_map_is_written_once_a_day_and_an_old_one_stays(self):
        from datetime import datetime, timedelta, timezone
        sc, days = self.sc, []
        def chart(day, _download):
            days.append(day.isoformat())
            if day.isoformat() == "2026-12-24":
                raise OSError("404")
            return self.chart(46.8, 10.5)
        now = datetime(2026, 12, 25, 3, tzinfo=timezone.utc)
        with tempfile.TemporaryDirectory() as folder, patch.object(sc, "_chart", chart), \
                patch.object(sc, "last_seen", lambda *_: None):
            write = lambda when: sc.write_white(when, None, folder, pipeline.atomic_bytes, pipeline.atomic_json)
            self.assertTrue(write(now))
            sidecar = json.loads((Path(folder) / "ground-white.bc4.json").read_text())
            # The renderer refuses a sidecar with a key it does not know.
            self.assertEqual(set(sidecar), {"schema_version", "asset", "width", "height", "row_stride_bytes", "payload_bytes",
                "pixel_format", "color_space", "origin", "source_object_path", "source_width", "source_height",
                "source_blocks", "filter", "layout", "mips"})
            self.assertEqual(sidecar["payload_bytes"], (Path(folder) / "ground-white.bc4").stat().st_size)
            self.assertTrue(sidecar["source_object_path"].endswith("/20261223"))
            self.assertFalse(write(now))
            self.assertEqual(days, ["2026-12-24", "2026-12-23", "2026-12-24"])
            before = (Path(folder) / "ground-white.bc4").read_bytes()
            with patch.object(sc, "_chart", unittest.mock.Mock(side_effect=OSError("offline"))):
                self.assertFalse(write(now + timedelta(days=2)))
            self.assertEqual((Path(folder) / "ground-white.bc4").read_bytes(), before)

    def test_it_never_fails_the_update(self):
        with patch.object(self.sc, "write_white", side_effect=RuntimeError("no")) as write, \
                patch("sys.stderr", io.StringIO()):
            pipeline.ground_white()
            write.assert_called_once()
            with patch.dict(os.environ, {"EARTH_NATIVE_NO_SNOW": "1"}):
                pipeline.ground_white()
            write.assert_called_once()

if __name__ == "__main__":
    unittest.main()


class CloudDetailTests(unittest.TestCase):
    def test_structure_marks_flat_areas_and_ranks_bright_cloud(self):
        rng = np.random.default_rng(3)
        # A skewed cumulus field (few bright texels over a dark sea) beside a
        # flat deck with JPEG-like noise.
        cumulus = np.clip(20 + 200 * (rng.random((64, 64)) > 0.9) + rng.normal(0, 4, (64, 64)), 0, 255)
        deck = np.clip(180 + rng.normal(0, 2, (64, 64)), 0, 255)
        z, sd = cloud_detail._structure(np.hstack([cumulus, deck]).astype(np.uint8))
        self.assertTrue((sd[8:-8, 72:-8] < cloud_detail.STRUCTURE_SD).all())     # the deck: no data
        self.assertGreater(float((sd[8:-8, 8:56] > cloud_detail.STRUCTURE_SD).mean()), 0.95)
        bright = cumulus[8:-8, 8:56] > 120
        self.assertGreater(float(z[8:-8, 8:56][bright].mean()), 1.0)

    def test_gaussianised_structure_keeps_the_cover_quantile(self):
        rng = np.random.default_rng(4)
        # Skewed codes (z-scores of a cumulus field), 0 = no data.
        z = np.where(rng.random(20000) > 0.9, 2.5, -0.3) + rng.normal(0, 0.2, 20000)
        coded = np.clip(np.round((0.5 + 0.15 * z) * 255), 1, 255).astype(np.uint8)
        coded[:2000] = 0
        out = cloud_detail.gaussianise(coded, np.bincount(coded, minlength=256).astype(float))
        self.assertTrue((out[:2000] == 0).all())
        valid = out[2000:].astype(np.float32) / 255
        # A cut at the normal quantile for 10 % cover keeps ~10 %.
        self.assertAlmostEqual(float((valid > 0.5 + 0.15 * 1.2816).mean()), 0.10, delta=0.03)

    def test_mips_average_only_imaged_texels(self):
        level = np.zeros((8, 16), np.uint8)
        level[:, :8] = 200
        level[0, 8] = 100       # one imaged texel in an otherwise empty block
        mips = cloud_detail.mips(level)
        self.assertEqual(mips[1].shape, (4, 8))
        self.assertEqual(int(mips[1][0, 0]), 200)
        self.assertEqual(int(mips[1][0, 4]), 0)      # under two imaged texels: no data
        edge = np.full((8, 16), 200, np.uint8)
        edge[0, 0] = 0                                # three of four imaged: still no data
        self.assertEqual(int(cloud_detail.mips(edge)[1][0, 0]), 0)
        self.assertEqual(int(cloud_detail.mips(edge)[1][0, 1]), 200)

    def test_visible_band_is_probed_where_the_disk_is_sunlit(self):
        boxes = []
        def fake(server, layer, when, lat0, lon0, lat1, lon1, width, height):
            boxes.append(((lat0 + lat1) / 2, (lon0 + lon1) / 2))
            return np.tile(np.arange(64, dtype=np.uint8) * 3, (64, 1))
        # 21Z: Himawari's sub-point (140.7 E) is before dawn, its east is lit.
        when = pipeline.datetime(2026, 11, 6, 21, tzinfo=pipeline.timezone.utc)
        with patch.object(cloud_detail, "_getmap", side_effect=fake):
            self.assertTrue(cloud_detail._available("s", "vis", when, 140.7, visible=True))
            self.assertTrue(cloud_detail._available("s", "ir", when, 140.7))
        self.assertGreater((boxes[0][1] - 140.7) % 360.0, 20.0)   # probed east, in daylight
        self.assertLess((boxes[0][1] - 140.7) % 360.0, 90.0)
        self.assertAlmostEqual(boxes[1][1], 140.7)    # infrared at the sub-point
        midnight = pipeline.datetime(2026, 11, 6, 15, tzinfo=pipeline.timezone.utc)
        with patch.object(cloud_detail, "_getmap", side_effect=fake):
            self.assertFalse(cloud_detail._available("s", "vis", midnight, 140.7, visible=True))

    def test_payload_round_trips_through_bc4(self):
        rng = np.random.default_rng(5)
        level = rng.integers(1, 256, (32, 64)).astype(np.uint8)
        with patch.object(cloud_detail, "HEIGHT", 32), patch.object(cloud_detail, "WIDTH", 64):
            payload, meta = cloud_detail.write(None, level, pipeline.datetime(2026, 11, 6, 1, tzinfo=pipeline.timezone.utc))
        self.assertEqual(meta["pixel_format"], "bc4")
        self.assertEqual(meta["payload_bytes"], len(payload))
        decoded = bcn.decode_bc4(payload[:meta["mips"][1]["byte_offset"]], 64, 32)
        self.assertLess(float(np.abs(decoded.astype(int) - level.astype(int)).mean()), 12)

    def test_coloured_infrared_tops_read_as_coldest(self):
        rgb = np.zeros((2, 2, 3), np.uint8)
        rgb[0, 0] = (120, 120, 120)
        rgb[0, 1] = (255, 0, 0)
        buffer = io.BytesIO(); Image.fromarray(rgb).save(buffer, "PNG")
        with patch.object(cloud_detail, "_get", return_value=("image/png", buffer.getvalue() + b"0" * 1000)):
            grey = cloud_detail._getmap("x", "layer", pipeline.datetime(2026, 11, 6, tzinfo=pipeline.timezone.utc), 0, 0, 1, 1, 2, 2)
        self.assertEqual(int(grey[0, 0]), 120)
        self.assertEqual(int(grey[0, 1]), 255)



class PruneGenerationsTest(unittest.TestCase):
    def test_cloud_only_leftovers_go_and_kept_or_fresh_ones_stay(self):
        with tempfile.TemporaryDirectory() as tmp:
            weather = Path(tmp)
            old = time.time() - 7200
            def generation(name, files, mtime=old):
                path = weather / name
                path.mkdir()
                for f in files:
                    (path / f).write_bytes(b"x")
                os.utime(path, (mtime, mtime))
                return path
            cloud_only = [generation(f"20261106T06-179396347{i}", ["clouds.bgra", "clouds.bgra.json"]) for i in range(3)]
            full_old = generation("20261106T12-1793990000", ["fields.bgra", "fields.bgra.json", "clouds.bgra"])
            retained = generation("20261106T18-1794000000", ["clouds.bgra", "clouds.bgra.json"])
            foreign = generation("20261106T19-1794001000", ["clouds.bgra", "notes.txt"])
            writing = generation("20261107T00-1794010000", ["clouds.bgra"], mtime=time.time())
            newest = [generation(f"20261107T0{i}-179405000{i}", ["fields.bgra", "fields.bgra.json"]) for i in (6, 7)]
            preview = generation("preview-kp3-1794000000", ["fields.bgra", "fields.bgra.json"])
            removed = pipeline.prune_generations(weather, {retained})
            for path in cloud_only + [full_old, preview]:
                self.assertFalse(path.exists(), path.name)
            for path in [retained, foreign, writing] + newest:
                self.assertTrue(path.exists(), path.name)
            self.assertEqual(len(removed), 5)


class LightningTests(unittest.TestCase):
    def test_flashes_land_on_the_weather_grid(self):
        import lightning_glm as glm
        grid = glm.flash_grid([0.1, 0.1, 89.9, -45.0], [0.1, 0.1, -179.9, 179.9])
        self.assertEqual(grid.shape, (720, 1440))
        self.assertEqual(float(grid.sum()), 4.0)
        self.assertEqual(float(grid[359, 720]), 2.0)        # just north-east of 0, 0
        self.assertEqual(float(grid[0, 0]), 1.0)            # the north-west corner
        self.assertEqual(float(grid[540, 1439]), 1.0)

    def test_a_mapper_watches_a_disc_around_its_longitude(self):
        import lightning_glm as glm
        east = glm.coverage(-75.2)
        column = lambda lon: int((lon + 180.0) * 4)
        row = lambda lat: int((90.0 - lat) * 4)
        self.assertEqual(float(east[row(0.0), column(-75.0)]), 1.0)
        self.assertEqual(float(east[row(40.0), column(-100.0)]), 1.0)     # Kansas
        self.assertEqual(float(east[row(0.0), column(-10.0)]), 0.0)       # beyond its limb
        self.assertEqual(float(east[row(70.0), column(-75.0)]), 0.0)
        self.assertEqual(float(east[row(50.0), column(10.0)]), 0.0)       # Europe: no mapper here
        self.assertAlmostEqual(float(east.mean()), 0.154, delta=0.01)

    def test_old_flashes_fade(self):
        import lightning_glm as glm
        density = np.full((2, 2), 8.0, np.float32)
        np.testing.assert_allclose(glm.decayed(density, glm.HALF_LIFE_MINUTES), 4.0)
        np.testing.assert_allclose(glm.decayed(density, 0.0), 8.0)
        np.testing.assert_allclose(glm.decayed(density, -5.0), 8.0)       # a clock set back fades nothing

    def test_the_newest_files_of_a_listing_are_taken(self):
        import lightning_glm as glm
        names = [f"GLM-L2-LCFA/2026/313/12/OR_GLM-L2-LCFA_G19_s2026313120{n}000_e0_c0.nc" for n in (2, 0, 4, 1)]
        listing = "".join(f"<Contents><Key>{name}</Key><Size>1</Size></Contents>" for name in names)
        self.assertEqual(glm.latest_keys(listing, 2), [names[0], names[2]])
        self.assertEqual(glm.latest_keys("<ListBucketResult></ListBucketResult>", 3), [])

    def test_one_run_reads_both_satellites_and_remembers(self):
        import h5py
        import lightning_glm as glm
        from datetime import datetime, timezone

        def flash_file(lat, lon, quality):
            buffer = io.BytesIO()
            with h5py.File(buffer, "w") as out:
                out["flash_lat"] = np.asarray(lat, np.float32)
                out["flash_lon"] = np.asarray(lon, np.float32)
                out["flash_quality_flag"] = np.asarray(quality, np.int16)
            return buffer.getvalue()

        def download(url, **_):
            if "list-type=2" in url:
                if "noaa-goes18" in url:
                    raise OSError("bucket unreachable")
                return b"<Key>GLM-L2-LCFA/2026/278/12/a.nc</Key><Key>GLM-L2-LCFA/2026/278/12/b.nc</Key>"
            return flash_file([10.0, 10.0, 10.0], [-80.0, -80.0, -80.0], [0, 0, 3])

        def offline(url, **_):
            raise OSError("offline")
        now = datetime(2026, 10, 5, 12, 30, tzinfo=timezone.utc)
        with tempfile.TemporaryDirectory() as directory:
            quiet = lambda seconds: None                                  # no waiting between retries
            density, covered = glm.build(now, download, Path(directory), sleep=quiet)
            cell = (int((90.0 - 10.0) * 4), int((-80.0 + 180.0) * 4))
            self.assertEqual(float(density[cell]), 4.0)                   # two good flashes in each of two files
            self.assertEqual(float(covered[cell]), 1.0)
            self.assertEqual(float(covered[cell[0], int((-170.0 + 180.0) * 4)]), 0.0)   # GOES-18 did not answer
            later = datetime(2026, 10, 5, 13, 0, tzinfo=timezone.utc)
            density, _ = glm.build(later, download, Path(directory), sleep=quiet)
            self.assertAlmostEqual(float(density[cell]), 4.0 * 0.5 + 4.0, places=4)     # half an hour: half, plus the new
            with self.assertRaisesRegex(ValueError, "no lightning mapper"):
                glm.build(later, offline, Path(directory), sleep=quiet)

    def test_watched_storms_are_where_flashes_were_seen(self):
        packed = np.zeros((720, 1440, 3), np.uint8)
        packed[..., 1] = 60                                  # unstable everywhere
        packed[..., 2] = 200                                 # the model rains everywhere
        convection = np.zeros((720, 1440), np.float32)
        convection[300:304, 400:404] = 1.0                   # a cold top the mapper saw no flash in
        convection[300:304, 1000:1004] = 1.0                 # a cold top outside the mapper's view
        density = np.zeros((720, 1440), np.float32)
        density[340, 420] = 5.0                              # flashes away from any cold top
        watched = np.zeros((720, 1440), np.float32)
        watched[:, :720] = 1.0
        plain = pipeline.steer_storms(packed, convection)
        steered = pipeline.steer_storms(packed, convection, (density, watched))
        self.assertGreaterEqual(int(steered[340, 420, 1]), int(0.40 * 255) - 1)        # a storm where it flashed
        self.assertGreaterEqual(int(steered[340, 421, 0]), int(0.85 * 255) - 1)        # and just beside it
        self.assertEqual(int(steered[301, 401, 2]), 50)                                # watched, silent: rain cut, no storm
        np.testing.assert_array_equal(steered[:, 800:], plain[:, 800:])               # unwatched: as without it
        np.testing.assert_array_equal(pipeline.steer_storms(packed, None, (density, watched))[:, 800:], packed[:, 800:])


class SurfaceWindTests(unittest.TestCase):
    INDEX = "\n".join([
        "1:0:d=x:TCDC:entire atmosphere:anl:", "2:100:d=x:CAPE:surface:anl:",
        "3:400:d=x:PRATE:surface:anl:",
        "4:600:d=x:CWAT:entire atmosphere (considered as a single layer):anl:",
        "5:900:d=x:LCDC:low cloud layer:anl:", "6:1000:d=x:TMP:surface:anl:",
        "7:1200:d=x:UGRD:10 m above ground:anl:", "8:1500:d=x:VGRD:10 m above ground:anl:",
        "9:1800:d=x:TMP:2 m above ground:anl:"])

    def test_the_wind_fields_are_found_but_not_required(self):
        ranges = pipeline.select_ranges(self.INDEX)
        self.assertEqual(ranges["u10"], (1200, 1499))
        self.assertEqual(ranges["v10"], (1500, 1799))
        without = "\n".join(line for line in self.INDEX.splitlines() if "10 m above ground" not in line)
        self.assertNotIn("u10", pipeline.select_ranges(without))
        self.assertIn("skin", pipeline.select_ranges(without))

    def test_wind_bytes_hold_speed_and_direction(self):
        u = np.array([[0.0, 30.0, -60.0, 100.0]], np.float32)
        v = np.array([[0.0, 0.0, 0.0, 0.0]], np.float32)
        texels = pipeline.wind_texels(u, v)
        self.assertEqual(texels.shape, (1, 4, 3))
        self.assertEqual(texels[0, 0].tolist(), [0, 128, 128])      # calm
        self.assertEqual(texels[0, 1].tolist(), [255, 191, 128])    # 30 m/s from the west
        self.assertEqual(texels[0, 2].tolist(), [255, 0, 128])      # speed clamps at 30, direction at 60
        self.assertEqual(texels[0, 3].tolist(), [255, 255, 128])

    def test_a_new_cycle_writes_the_wind_and_names_it_in_the_manifest(self):
        from datetime import datetime, timezone
        now = datetime(2026, 10, 5, 12, 30, tzinfo=timezone.utc)
        with tempfile.TemporaryDirectory() as directory, patch.object(pipeline, "DATA", Path(directory)), \
                patch.object(pipeline, "datetime") as clock, \
                patch.object(pipeline, "download", return_value=self.INDEX.encode()), \
                patch.object(pipeline, "decode_grib", return_value=np.full((720, 1440), 3.0)), \
                patch.object(pipeline, "aurora_field", return_value=(np.zeros((720, 1440), np.uint8), 0)), \
                patch.object(pipeline, "aerosol_field", side_effect=OSError("offline")), \
                patch.object(pipeline, "sea_ice_field", side_effect=OSError("offline")), \
                patch.object(pipeline, "live_clouds", side_effect=OSError("offline")):
            clock.now.return_value = now
            result = pipeline.weather()
            wind = Path(result["wind_texture"])
            self.assertEqual(wind.name, "wind.bgra")
            self.assertEqual(wind.parent, Path(result["texture"]).parent)
            self.assertEqual(result["wind_unix_utc"], result["valid_unix_utc"])
            texels = np.frombuffer(wind.read_bytes(), np.uint8).reshape(720, 1440, 4)
            # u = v = 3 m/s: speed 4.24 / 30, components 0.5 + 3 / 120; stored blue, green, red, alpha.
            self.assertEqual(texels[100, 200].tolist(), [134, 134, 36, 255])
            self.assertTrue((Path(directory) / "weather" / "gfs-wind.npy").is_file())
            # The same cycle again: the cached wind is written into the new generation.
            clock.now.return_value = now.replace(minute=45)
            again = pipeline.weather()
            self.assertNotEqual(again["wind_texture"], result["wind_texture"])
            self.assertTrue(Path(again["wind_texture"]).is_file())

    def test_the_cycle_already_shown_survives_a_dead_model_server(self):
        # 2026-11-10: a connection reset on the index of the cycle the job
        # already held made it publish the cycle six hours before it.
        from datetime import datetime, timezone
        now = datetime(2026, 10, 5, 12, 30, tzinfo=timezone.utc)
        with tempfile.TemporaryDirectory() as directory, patch.object(pipeline, "DATA", Path(directory)), \
                patch.object(pipeline, "datetime") as clock, \
                patch.object(pipeline, "decode_grib", return_value=np.full((720, 1440), 3.0)), \
                patch.object(pipeline, "aurora_field", return_value=(np.zeros((720, 1440), np.uint8), 0)), \
                patch.object(pipeline, "aerosol_field", side_effect=OSError("offline")), \
                patch.object(pipeline, "sea_ice_field", side_effect=OSError("offline")), \
                patch.object(pipeline, "live_clouds", side_effect=OSError("offline")):
            clock.now.return_value = now
            with patch.object(pipeline, "download", return_value=self.INDEX.encode()):
                first = pipeline.weather()
            clock.now.return_value = now.replace(minute=45)
            with patch.object(pipeline, "download", side_effect=ConnectionResetError(104, "Connection reset by peer")) as server:
                again = pipeline.weather()
            self.assertEqual(again["valid_unix_utc"], first["valid_unix_utc"])
            self.assertNotEqual(again["texture"], first["texture"])
            self.assertTrue(Path(again["wind_texture"]).is_file())
            # Nothing was asked of the model's server for the cycle in hand.
            self.assertEqual([call for call in server.call_args_list if "noaa-gfs" in str(call)], [])
            # Without its wind, the index is asked for; a dead server then
            # costs only the wind.
            (Path(directory) / "weather" / "gfs-wind.npy").unlink()
            clock.now.return_value = now.replace(minute=50)
            with patch.object(pipeline, "download", side_effect=ConnectionResetError(104, "Connection reset by peer")):
                windless = pipeline.weather()
            self.assertEqual(windless["valid_unix_utc"], first["valid_unix_utc"])
            self.assertNotIn("wind_texture", windless)

    def test_generations_holding_wind_are_still_pruned(self):
        self.assertTrue({"wind.bgra", "wind.bgra.json"} <= pipeline.GENERATION_FILES)
