---
harnx: minor
---

Web links in the TUI are clickable in terminals that support OSC 8 hyperlinks, in rendered Markdown and in the `→` rows below messages, tool results and documents. Harnx adds no hyperlinks in tool approval dialogs, because a link's text could hide where it goes. Your terminal may still detect a URL shown there and make it clickable. Some terminals need a modifier, such as Shift+click in Kitty and WezTerm or Cmd+click in iTerm2. The `→` rows no longer cut off long URLs: they wrap at the edge of the screen without added spaces, so terminals that detect URLs themselves get the whole link too.
