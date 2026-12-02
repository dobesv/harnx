# Files are provisioned by the long-lived proxy on the bash host, not in this VFS.
additions = tools.proxy_auth_environment()
if additions.get("is_error") or additions.get("isError"):
    raise RuntimeError("proxy auth environment lookup failed")


def env_entries(env):
    # bash_exec takes env as a list of {name, value}; older callers send a map.
    if isinstance(env, dict):
        return [{"name": name, "value": value} for name, value in env.items()]
    if isinstance(env, list):
        return env
    return []


provider_env = additions.get("env")
if not isinstance(provider_env, dict):
    raise RuntimeError("malformed proxy auth environment result")

args = tool_input()["arguments"]
caller_env = env_entries(args.get("env"))
caller_names = [entry.get("name") for entry in caller_env if isinstance(entry, dict)]
# Existing caller entries win, including explicit proxy/CA overrides.
env = [
    entry
    for entry in env_entries(provider_env)
    if entry["name"] not in caller_names
]
env.extend(caller_env)
args["env"] = env
respond(call_next(args))
