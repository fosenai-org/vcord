import sys

if len(sys.argv) > 1 and sys.argv[1] == "export":
    sys.argv.pop(1)
    from .experience_export import main
else:
    from .entry import main

raise SystemExit(main())
