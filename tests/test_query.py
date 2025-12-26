import asyncio
import unittest

from wox_plugin import Context, Query, QueryEnv, QueryType, Selection, SelectionType

from src.main import StravaPlugin


class FakeAPI:
    async def get_setting(self, ctx, key):  # noqa: ANN001
        return ""

    async def save_setting(self, ctx, key, value, is_platform_specific):  # noqa: ANN001
        return None

    async def notify(self, ctx, message):  # noqa: ANN001
        return None

    async def log(self, ctx, level, msg):  # noqa: ANN001
        return None


class TestStravaPlugin(unittest.TestCase):
    def setUp(self):
        self.plugin = StravaPlugin()
        self.plugin.api = FakeAPI()

    def test_query_returns_unauthorized_result_when_missing_settings(self):
        query = Query(
            id="test",
            type=QueryType.INPUT,
            raw_query="strava",
            selection=Selection(type=SelectionType.TEXT, text=""),
            env=QueryEnv(),
            trigger_keyword="strava",
            command="",
            search="",
        )
        results = asyncio.run(self.plugin.query(Context.new(), query))
        self.assertTrue(results)
        self.assertEqual(results[0].title, "i18n:unauthorized_title")


if __name__ == "__main__":
    unittest.main()
