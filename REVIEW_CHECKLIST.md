# Pre-Commit Review Checklist

Review these files before the first public commit:

1. `README.md`
   - Replace benchmark placeholders.
   - Add your preferred license.
   - Confirm the public positioning matches the role/company you are targeting.

2. `.env.example`
   - Verify no real addresses, keys, or private endpoints remain.
   - Decide whether you want to keep or further simplify the strategy-related environment fields.

3. `core/src/main.rs`
   - Confirm you are comfortable exposing the current level of route-evaluation logic.
   - If you want to hide more strategy detail, this is the main file to trim further.

4. `scanners/polygon_scanner.py`
   - Confirm the public scanner behavior and fallback endpoints are acceptable.
   - Remove any remaining operational messages you do not want recruiters to see.

5. `START_ARBITRAGE.bat`
   - Decide whether to keep it as a convenience script or replace it with a shorter demo launcher.

6. `SECURITY_REDACTIONS.md`
   - Confirm the explanation of omitted assets is accurate.
