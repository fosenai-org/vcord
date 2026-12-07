# Sourced by the acceptance runner. A count is a diagnostic, not an oracle.
# Call only after the child command exits zero (the runner uses &&).
acceptance_summary_ok() {
  awk -v mode="${2:-plain}" '
    { last = $0 }
    END {
      pattern = "^summary[[:space:]]+pass=[1-9][0-9]* failed=0$"
      if (mode == "bsd_flags")
        pattern = "^summary[[:space:]]+pass=[1-9][0-9]* failed=0 bsd_flags=(pass|not_run)$"
      else if (mode != "plain") exit 1
      exit !(last ~ pattern)
    }
  ' "$1"
}
