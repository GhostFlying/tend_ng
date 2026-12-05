"""Synthetic originals used by the Router and Runner cross-Issue fixture."""
SOURCE = "Isolated authored report source"
READER = "先读隔离 Issue 的原报告"
# Each ordinary report fits the Runner sync budget, but their joined history
# is larger than the 1 MiB Runner Issue read budget.
ORIGINALS = tuple(f"Authored original {version}.\n" + "a" * 216_000 for version in range(5))
RELAY = "Router relay only. The report was delivered."
DISCUSSION = "Preserved source discussion with the original context."
