"""Built-in offline mock scenarios adapted from old Nexus."""

from .bash_wait import SCENARIO as bash_wait
from .cancel import SCENARIO as cancel
from .context_pressure import SCENARIO as context_pressure
from .eval_cargo_test_fail import SCENARIO as eval_cargo_test_fail
from .eval_fork_explore import SCENARIO as eval_fork_explore
from .eval_pytest_long_log import SCENARIO as eval_pytest_long_log
from .eval_repeat_read import SCENARIO as eval_repeat_read
from .fork_subagent import SCENARIO as fork_subagent
from .hello import SCENARIO as hello
from .manager_demo import SCENARIO as manager_demo
from .parallel_subagents import SCENARIO as parallel_subagents
from .parallel_tools import SCENARIO as parallel_tools
from .provider_failure import SCENARIO as provider_failure
from .question import SCENARIO as question
from .streaming_rich import SCENARIO as streaming_rich
from .stress import SCENARIO as stress
from .tool_echo import SCENARIO as tool_echo
from .tool_marathon import SCENARIO as tool_marathon

CATALOG = {
    s.name: s
    for s in (
        hello,
        tool_marathon,
        bash_wait,
        cancel,
        parallel_tools,
        question,
        streaming_rich,
        stress,
        provider_failure,
        parallel_subagents,
        fork_subagent,
        context_pressure,
        manager_demo,
        tool_echo,
        eval_cargo_test_fail,
        eval_pytest_long_log,
        eval_repeat_read,
        eval_fork_explore,
    )
}
