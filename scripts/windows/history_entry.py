"""Add an entry to Quill's history, or find it again. For check-msi.ps1.

    python history_entry.py add|find <history.db>
"""

import sqlite3
import sys

ENTRY = ("rewrite", "Smoke text from 1.0.0", "Smoke result from 1.0.0")

action, path = sys.argv[1:]
# `mode=rw`: a missing file is an error, and not a new database.
connection = sqlite3.connect(f"file:{path}?mode=rw", uri=True, timeout=30)
if action == "add":
    with connection:
        connection.execute(
            "INSERT INTO history (mode, original_text, output_text) VALUES (?, ?, ?)",
            ENTRY,
        )
    print("added an entry to the history")
elif action == "find":
    query = "SELECT mode, original_text, output_text FROM history"
    entries = connection.execute(query).fetchall()
    if entries != [ENTRY]:
        sys.exit(f"the history has {entries}, and not only the entry of 1.0.0")
    print("the entry is still in the history")
else:
    sys.exit(f"unknown action {action}")
connection.close()
