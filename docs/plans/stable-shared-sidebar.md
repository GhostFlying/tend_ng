# Stable shared navigation between main Chat and Feishu suggestions

## Goal and boundaries

Keep the shared global navigation fixed when a user clicks between the main
Chat and Feishu suggestions in the same document. Use the main Chat sidebar as
the baseline for entry order, spacing, type, background and responsive
breakpoints: a 288px rail on wide desktop screens and a 64px icon rail from
761px through 1023px. Keep five items in the phone navigation, including the
notification entry.

Only the current navigation item highlight and the page body may change between
the two routes. Keep the Feishu content layout, scan controls, list/detail
layout and dialogs. Keep the notification entry and popover available from the
Feishu content header on desktop and from the shared phone navigation on
mobile. Do not change APIs, storage, routing or deployment behavior.

## Implementation

- Render the same sidebar children in the same order for both routes. Keep the
  notification entry in the content header instead of injecting it into the
  Feishu rail.
- Scope the Feishu color tokens to `.fs-page` rather than the whole app so the
  shared sidebar uses the main Chat colors.
- Delete the Feishu-only sidebar and phone-navigation size, padding, type and
  breakpoint overrides, leaving the shared stylesheet as the single source of
  truth. Keep the narrower Feishu content thresholds needed by its two-column
  board.

## Verification

- Extend `web/tests/feishu-sidebar.mjs` to click main Chat to Feishu suggestions
  and back in one document. Assert a navigation probe survives the round trip
  and compare brand, navigation order, entry x/y/width/height, type, sidebar
  background, resource area and phone items at 1440, 1100, 1024, 900, 761, 760
  and 390 pixels.
- Check the notification entry is visible on both routes at each breakpoint,
  open its popover, verify the activity link, and keep the scan menu and
  list/detail flow usable.
- At 1440px and 900px, start with a fresh browser context on each route. In
  the Chat-first run, hold the built Feishu stylesheet request and measure the
  rail both before the stylesheet arrives and after the Feishu content renders.
  Keep both route changes in the same document and compare the sidebar, brand,
  connection indicator, and navigation coordinates. Resize a live tab across
  the collapse breakpoint and back to cover the existing responsive behavior.
- Exercise the Feishu notification content with paginated activities, keyboard
  dismissal and focus return, and navigation to an Issue from the popover.
  Keep requests on local fixtures and save built-app screenshots and absolute
  coordinates outside the repo for delivery.
- Verify that each fully rendered route exposes exactly one visible notification
  control at every tested width, with only the shared phone control visible on
  phones. Verify that loading an older page appends to the open popover without
  removing the newest activity. In isolated builds, restore duplicate mobile
  controls and replace rather than append activities to make sure each
  assertion detects the corresponding regression.
- Run Web typecheck, lint, format check, unit tests and build. Serve the built
  app, run the Chromium comparison, inspect screenshots, and stop at a pull
  request with passing PR checks. Do not merge or deploy.
