"""Synthetic originals used by the Router and Runner cross-Issue fixture."""
SOURCE = "Isolated authored report source"
READER = "先读隔离 Issue 的原报告"
# Each ordinary report fits the Runner sync budget, but their joined history
# is larger than the 1 MiB Runner Issue read budget.
ORIGINALS = tuple(f"Authored original {version}.\n" + "a" * 216_000 for version in range(5))
RELAY = "Router relay only. The report was delivered."
DISCUSSION = "Preserved source discussion with the original context."


ATTACHMENT_SOURCE = "Report with a large evidence set"
ATTACHMENT_TITLE = ATTACHMENT_SOURCE.ljust(1000, "x")
ATTACHMENT_READER = "Read the original and all evidence references"
ATTACHMENT_COUNT = 700
SMALL_REPORT = "Earlier independently published report."
LARGE_REPORT = "Report with all evidence.\n" + "b" * 216_000
LARGE_RELAY = "Legacy published relay.\n" + "c" * 216_000
