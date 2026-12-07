"""Frozen review routing policy; native workflow remains completion authority."""
import re

COMMAND = "python3 -I /http/check.py"
MARKER = " --cord-review-obligation "


def command(marker):
    if not isinstance(marker, str) or not re.fullmatch(r"sha256:[a-f0-9]{64}", marker):
        raise ValueError("review obligation requires a frozen contract digest")
    return COMMAND + MARKER + marker[7:]


def settings(config):
    value = config.get("review_obligation")
    if value is None:
        if "review_obligation" in config:
            raise ValueError("review obligation must be an object")
        return None
    if (not isinstance(value, dict) or set(value) != {"sha256", "opportunities"}
            or type(value["opportunities"]) is not int or value["opportunities"] not in (1, 2)
            or config.get("id") != "overall" or config.get("command") != COMMAND
            or config.get("model_public_verification") is not True
            or config.get("repair_session") != "fresh"
            or value["opportunities"] == 1 and config.get("paired_feedback")):
        raise ValueError("invalid frozen review obligation")
    command(value["sha256"])
    return value


def opportunity(config, index):
    value = settings(config)
    if value and index == value["opportunities"]:
        return "review", command(value["sha256"])
    return config.get("id"), config["command"]


def valid_command(value, ident):
    if ident == "review":
        return isinstance(value, str) and bool(re.fullmatch(re.escape(COMMAND + MARKER) + r"[a-f0-9]{64}", value))
    return value == COMMAND
