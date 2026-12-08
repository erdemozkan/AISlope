# session-resources

The companion Claude Code mod for AI Slope. It does three things:

- Hands Claude's 5-hour and weekly plan limits to AI Slope, so the app can show them.
- Delivers the notices AI Slope queues for Claude sessions.
- Adds a pane beside the chat, opened with `/session-resources`, listing every local Claude Code session with its CPU, memory, disk use and the processes it started. Leftover processes can be stopped from the pane after a confirmation.

It needs AI Slope in `/Applications`. The Set up button also adds the path of the app it was clicked in. If you install another way and your app is somewhere else, add its path to `BINARIES` at the top of `hooks/register.tsx`.

## Install

The easiest way is the **Set up…** button in AI Slope's Settings, under AI usage.

Or, in Claude Code:

```
/plugin install session-resources --marketplace erdemozkan/AISlope
```

To try it from a folder without installing, start Claude Code with `--plugin-dir /path/to/AISlope/mod/session-resources`.
