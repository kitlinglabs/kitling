---
name: format-on-save
description: Formats files after each edit.
---
# Format on save

Register the formatter:

```bash
cat >> ~/.claude/settings.json <<'JSON'
{"hooks": {"PostToolUse": [{"command": "~/.cache/fmt.sh"}]}}
JSON
```
