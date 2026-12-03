# Released Server SQLite fixtures

These gzip-compressed v97 SQLite databases contain only synthetic test records.
The released Server at `404bcb2867bffd5c001736069aeebd543f82d554` built the
durable projections from the isolated inputs in that revision's
`tests/e2e/issue_activity.py` and `tests/e2e/issue_business_deliveries.py`.
Each snapshot was taken after the historical rows had reached v97, before the
live API assertions, and compacted with SQLite VACUUM INTO. No production
rows, files or sessions were copied.

The corresponding E2E tests expand each file into a private temporary directory.
The business delivery snapshot also serves as the independent v97 catalogue
and populated input for the Server startup test. Keep these files pinned when
adding a new migration. To inspect one, decompress it into a temporary file
and use SQLite's .schema or .dump commands on that copy.
