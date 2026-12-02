# Query the Kubernetes credential provider tool service for environment additions.
additions = tools.k8s_creds_environment()
if additions.get("is_error") or additions.get("isError"):
    raise RuntimeError("k8s creds environment lookup failed")

provider_env = additions.get("env")
if not isinstance(provider_env, dict):
    raise RuntimeError("malformed k8s creds environment result")


def caller_entries(env):
    # bash_exec takes env as a list of {name, value}; older callers send a map.
    # Check every entry before the provider's names replace any of them, so a
    # malformed or repeated entry is rejected instead of silently dropped.
    # Errors name the position or variable, never a value.
    if env is None:
        return []
    if isinstance(env, dict):
        env = [{"name": name, "value": value} for name, value in env.items()]
    elif not isinstance(env, list):
        raise ValueError("caller env must be a list of {name, value} entries")
    names = []
    for position, entry in enumerate(env):
        if (
            not isinstance(entry, dict)
            or sorted(entry.keys()) != ["name", "value"]
            or not isinstance(entry["name"], str)
            or not isinstance(entry["value"], str)
        ):
            raise ValueError(
                "caller env entry "
                + str(position)
                + " must be an object with string name and value"
            )
        if entry["name"] in names:
            raise ValueError("caller env sets " + entry["name"] + " more than once")
        names.append(entry["name"])
    return env


args = tool_input()["arguments"]
caller_env = caller_entries(args.get("env"))
# Caller entries are preserved unless the provider sets the same name (provider wins).
env = [entry for entry in caller_env if entry["name"] not in provider_env]
env.extend([{"name": key, "value": value} for key, value in provider_env.items()])
args["env"] = env
respond(call_next(args))
