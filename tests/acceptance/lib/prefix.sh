#!/bin/sh
# An owned synthetic prefix for contract suites, on the route users run:
# the product bin plus, when this run built one (PLG_TEST_NATIVE_DIR, set by
# run.sh), the native pair and a manifest naming it. Not installation evidence
# (the installer suites cover that). Without a native pair the prefix is a
# source install on the Python compatibility route.
# Callers set PRODUCT_ROOT (default: the checkout) and ROOT.

plg_prefix_bin() {
  cp -R "${PRODUCT_ROOT:-$ROOT}/bin" "$1/bin"
  if [ -n "${PLG_TEST_NATIVE_DIR:-}" ] && [ ! -e "$1/bin/cord-plg-native" ]; then
    for _n in cord-plg-native cord-plg-bootstrap; do
      python3 -B "$ROOT/tests/acceptance/lib/run_resources.py" copy "$PLG_TEST_NATIVE_DIR/$_n" "$1/bin/$_n"
      python3 -B "$ROOT/tests/acceptance/lib/run_resources.py" copy "$PLG_TEST_NATIVE_DIR/$_n.sha256" "$1/bin/$_n.sha256"
    done
  fi
}

# After the owner file exists: write the manifest for the copied native pair.
plg_prefix_manifest() {
  python3 "$ROOT/tests/acceptance/fixtures/native-prefix-manifest.py" "$1"
}
