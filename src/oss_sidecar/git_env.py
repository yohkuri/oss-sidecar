"""Git environment variables that select a repository or its config."""

import os

# What `git rev-parse --local-env-vars` lists: variables that choose the
# repository or its config. Inherited from the agent's environment, they
# would make Git read some other repository than the workspace.
REPO_ENV = (
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
)


def clear_repository_variables() -> None:
    for name in REPO_ENV:
        os.environ.pop(name, None)
