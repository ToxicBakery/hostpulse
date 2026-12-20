#!/usr/bin/env bash
# Example hostpulse-agent executable plugin for tag "box-locks".
# The file stem sets the tag name. Print one JSON value to stdout.
# Print nothing to omit this tag from the host report.

set -euo pipefail

host="${HOSTPULSE_HOST:-unknown}"

cat <<EOF
{
  "box": "${host}",
  "mode": "shared",
  "class": "workstation",
  "slots": [
    {"id": 1, "state": "busy", "job": "q617", "agent": "agent-1", "label": "test", "since": "13:11", "ends": "15:21"},
    {"id": 2, "state": "busy", "job": "q621", "agent": "agent-2", "label": "build", "since": "13:18", "ends": "14:48"},
    {"id": 3, "state": "free"},
    {"id": 4, "state": "free"}
  ],
  "queued": 1
}
EOF
