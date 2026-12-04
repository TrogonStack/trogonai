"""Exercise the live Calc document over its loopback UNO socket."""
import sys
import time

import uno
from com.sun.star.connection import NoConnectException


def open_workbook():
    context = uno.getComponentContext()
    resolver = context.ServiceManager.createInstanceWithContext(
        "com.sun.star.bridge.UnoUrlResolver", context
    )
    deadline = time.monotonic() + 45
    while time.monotonic() < deadline:
        try:
            remote = resolver.resolve(
                "uno:socket,host=127.0.0.1,port=20191;urp;StarOffice.ComponentContext"
            )
            desktop = remote.ServiceManager.createInstanceWithContext(
                "com.sun.star.frame.Desktop", remote
            )
            doc = desktop.getCurrentComponent()
            if doc and doc.supportsService("com.sun.star.sheet.SpreadsheetDocument"):
                return doc
        except NoConnectException:
            pass
        time.sleep(0.2)
    raise TimeoutError("could not reach the open Calc workbook over loopback")


def main():
    operation, marker, *values = sys.argv[1:]
    doc = open_workbook()
    sheet = doc.Sheets.getByIndex(0)
    seed = sheet.getCellRangeByName("A1")
    edit = sheet.getCellRangeByName("B3")
    controller = doc.getCurrentController()
    if operation == "seed":
        seed.String = marker
        controller.select(edit)
    assert doc.URL == "" and doc.isModified(), "expected an unsaved, modified workbook"
    assert seed.String == marker, f"A1 lost its marker: {seed.String!r}"
    selected = controller.getSelection().getRangeAddress()
    assert (selected.Sheet, selected.StartColumn, selected.StartRow,
            selected.EndColumn, selected.EndRow) == (0, 1, 2, 1, 2), "selection moved from B3"
    if operation == "edit":
        assert edit.String == "", f"B3 was already edited: {edit.String!r}"
        edit.String = values[0]
    elif operation not in ("seed", "verify"):
        raise ValueError(operation)
    expected = "" if operation == "seed" else values[0]
    assert edit.String == expected, f"expected B3={expected!r}, got {edit.String!r}"


if __name__ == "__main__":
    main()
