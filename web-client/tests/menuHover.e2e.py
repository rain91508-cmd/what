#!/usr/bin/env python3
"""Regression test for dropdown hover behavior in a running WHAT client.

Run with WHAT_URL=http://localhost:5173/ python3 tests/menuHover.e2e.py.
An optional Chromium executable can be supplied via WHAT_BROWSER_EXECUTABLE.
"""
import os

from playwright.sync_api import sync_playwright


HIGHLIGHT = 'rgb(227, 242, 253)'
TRANSPARENT = 'rgba(0, 0, 0, 0)'


def background(locator):
    return locator.evaluate('(element) => getComputedStyle(element).backgroundColor')


def move_to(page, locator, x_offset=None):
    box = locator.bounding_box()
    assert box is not None, 'Expected a visible element'
    x = box['x'] + (x_offset if x_offset is not None else box['width'] / 2)
    page.mouse.move(x, box['y'] + box['height'] / 2)


def main():
    url = os.environ.get('WHAT_URL', 'http://localhost:5173/')
    executable = (os.environ.get('WHAT_BROWSER_EXECUTABLE') or
                  os.environ.get('BROWSER_EXECUTABLE_PATH') or
                  os.environ.get('PLAYWRIGHT_BROWSER_EXECUTABLE_PATH'))
    with sync_playwright() as playwright:
        options = {'headless': True, 'args': ['--headless=new']}
        if executable:
            options['executable_path'] = executable
        browser = playwright.chromium.launch(**options)
        try:
            page = browser.new_page(viewport={'width': 1200, 'height': 800})
            page.goto(url, wait_until='domcontentloaded')
            page.locator('.menu-bar-item').get_by_text('Project', exact=True).click()
            dropdown = page.locator('.menu-dropdown')
            new = dropdown.locator('.menu-dropdown-item').filter(has_text='New Project')
            opened = dropdown.locator('.menu-dropdown-item').filter(has_text='Open Project')
            disabled = dropdown.locator('.menu-dropdown-item').filter(has_text='Compile')
            assert 'disabled' in (disabled.get_attribute('class') or ''), 'Compile should be disabled without a project'

            # Enter through the label, leave through padding, then enter the next row.
            move_to(page, new.locator('span'))
            move_to(page, new, 3)
            move_to(page, opened, 3)
            assert background(new) == TRANSPARENT, 'Previous row remained highlighted'
            assert background(new.locator('span')) == TRANSPARENT, 'Previous label remained highlighted'
            assert background(opened) == HIGHLIGHT, 'Current row is not highlighted'
            print('PASS moving from a label through padding clears the previous highlight')

            move_to(page, disabled, 3)
            assert background(opened) == TRANSPARENT, 'Previous enabled row remained highlighted'
            assert background(disabled) == TRANSPARENT, 'Disabled option was highlighted'
            print('PASS disabled items are not highlighted')

            move_to(page, page.locator('.menu-bar-item').get_by_text('View', exact=True))
            language = page.locator('.menu-dropdown-item').filter(has_text='Language')
            move_to(page, language, 3)
            submenu = page.locator('.menu-dropdown-item').filter(has_text='English')
            submenu.wait_for(state='visible')
            assert background(submenu) == HIGHLIGHT, 'Selected language lost its highlight'
            other = page.locator('.menu-dropdown-item').filter(has_text='Français')
            move_to(page, other)
            assert background(other) == HIGHLIGHT, 'Hovered language was not highlighted'
            assert background(submenu) == HIGHLIGHT, 'Selected language lost its highlight on hover'
            move_to(page, submenu)
            assert background(other) == TRANSPARENT, 'Previous language remained highlighted'
            submenu.click()
            assert page.locator('.menu-dropdown').count() == 0, 'Selecting a language did not close the menu'
            print('PASS submenu hover, selected language, and menu click')
        finally:
            browser.close()


if __name__ == '__main__':
    main()
