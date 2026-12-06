"""What differs between the agents: where the workspace is, whether the
pointer and a grant sentence are injected, how output is shaped, and which
events the global hook registers. Each `workspaces` returns candidates in
order; the caller drops any that is not a non-empty string.

See "Event mapping" in docs/design.md.
"""

from __future__ import annotations

import math
from types import ModuleType

from . import antigravity, claude, codex

AGENTS: dict[str, ModuleType] = {
    agent.NAME: agent for agent in (claude, codex, antigravity)
}

# Seconds per call, counted from the start of Python. Ceilings until measured.
BUDGETS = {"SessionStart": 5.0, "Stop": 5.0}
DEFAULT_BUDGET = 2.0
# The agent's own timeout sits this far above the budget, as a backstop.
TIMEOUT_MARGIN = 2


def budget(event: str) -> float:
    return BUDGETS.get(event, DEFAULT_BUDGET)


def timeout(event: str) -> int:
    return math.ceil(budget(event)) + TIMEOUT_MARGIN
