"""Drive the Markdown editors with real keys in isolated tmux PTYs."""

import json
from pathlib import Path
import tempfile
from uuid import uuid4

from paper_notes_terminal import Screen
from pdf_terminal import build_fixture_runner

PARENT = "- Parent"
CHILD = "- 子λ"
ORIGINAL = f"{PARENT}\n{CHILD}"
NESTED = f"{PARENT}\n    {CHILD}"
WRAPPED = "Start a wrapped paragraph with enough words to reach the next visual row and end at λζ"
APPENDED = f"\n- peer\n\n{WRAPPED}\n\n  \t- mixed\n"


def edit_markdown(screen, *, vim):
    if vim:
        screen.keys("j", "A")
        screen.expect("VIM INSERT")
    else:
        screen.keys("Down", "End", "Left", "Left", "S-Right", "S-Right")

    # The Standard selection includes both Unicode characters. Indentation must
    # keep the list item intact and leave the caret next to the original text.
    screen.keys("Tab")
    screen.expect_note(NESTED)
    screen.keys("!")
    screen.expect_note(NESTED + "!")

    screen.keys("C-u")
    screen.expect_note(ORIGINAL if vim else NESTED)
    screen.keys("C-r")
    screen.expect_note(NESTED + "!")

    screen.keys("BTab")
    screen.expect_note(ORIGINAL + "!")
    screen.keys("BTab", "End", "BSpace")
    screen.expect_note(ORIGINAL)

    screen.keys("Tab")
    screen.expect_note(NESTED)
    screen.paste(APPENDED)
    screen.expect_note(NESTED + APPENDED)

    screen.keys("Up", "BTab")
    outdented = (NESTED + APPENDED).replace("  \t- mixed", "- mixed")
    screen.expect_note(outdented)

    screen.resize(58, 18)
    screen.keys("Up", "Up", "End", "Left", "?")
    edited = outdented.replace("λζ", "λ?ζ")
    screen.expect("λ?ζ")
    screen.expect_note(edited)

    return edited


def reader_notes(runner, directory, *, vim):
    screen = Screen(runner, directory, rows=30)
    screen.note.write_text(ORIGINAL)

    with screen:
        screen.open_paper()
        screen.open_notes()
        if vim:
            screen.enable_vim()

        edited = edit_markdown(screen, vim=vim)
        screen.keys("C-g")
        screen.expect("Actions")
        screen.keys("Escape")
        screen.keys("Escape")

        if vim:
            screen.expect("VIM NORMAL")
            screen.keys("BTab", "Left")
            screen.expect("Page 1 / 2")
            screen.keys("Escape")

        screen.expect("Saved papers", "PDF terminal fixture")
        screen.expect_note(edited)
        screen.exit_dactyl()

    with screen:
        screen.expect("PDF terminal fixture")
        screen.keys("C-x", "p", "Enter")
        screen.expect("▀")
        screen.open_notes()
        screen.expect("Parent")
        screen.expect_note(edited)
        screen.exit_dactyl()


def show_all_notes(screen):
    screen.keys("C-x", "r", "Home", "Down", "Down", "Enter")
    screen.expect("All types", "1 note")


def detached_notes(runner, directory, *, vim):
    screen = Screen(runner, directory, rows=30)
    screen.note.write_text(ORIGINAL)

    with screen:
        screen.expect("PDF terminal fixture")
        show_all_notes(screen)
        screen.keys("e")
        screen.expect(PARENT)
        if vim:
            screen.enable_vim()

        edited = edit_markdown(screen, vim=vim)
        screen.keys("Escape")
        if vim:
            screen.expect("VIM NORMAL")
            screen.keys("Escape")

        screen.expect("All types")
        screen.expect_note(edited)
        screen.exit_dactyl()

    with screen:
        screen.expect("PDF terminal fixture")
        show_all_notes(screen)
        screen.keys("e")
        screen.expect("Parent")
        screen.expect_note(edited)
        screen.exit_dactyl()


def create_notebook(screen):
    project_id = str(uuid4())
    workspace = screen.profile / "library" / "workspace"
    notebook = workspace / "projects" / project_id / "notebook.md"
    notebook.parent.mkdir(parents=True)
    notebook.write_text(ORIGINAL)

    project = {
        "id": project_id,
        "name": "Survey",
        "archived": False,
        "papers": [],
    }
    queue = {
        "revision": str(uuid4()),
        "up_next": [],
        "reading": [],
        "finished": [],
    }
    (workspace / "research.json").write_text(json.dumps({"projects": [project], "queue": queue}))

    return notebook


def open_notebook(screen):
    screen.expect("Survey")
    screen.keys("C-x", "r", "End", "Right", "End", "Enter")
    screen.expect("Survey / Notebook", "e  Edit")


def project_notebook(runner, directory, *, vim):
    screen = Screen(runner, directory, rows=30)
    screen.note = create_notebook(screen)

    with screen:
        open_notebook(screen)
        screen.keys("e")
        screen.expect(PARENT, "Preview", "Ctrl-t")
        if vim:
            screen.enable_vim()

        edited = edit_markdown(screen, vim=vim)

        # The footer still works from the keyboard while Tab edits Markdown.
        screen.keys("C-g", "Right", "Enter")
        screen.expect("Ctrl-l", "Edit")
        screen.keys("C-l")
        screen.expect("Preview")
        screen.keys("Escape")
        if vim:
            screen.expect("VIM NORMAL")
            screen.keys("Escape")

        screen.expect("e  Edit", "Sources")
        screen.expect_note(edited)
        screen.exit_dactyl()

    with screen:
        open_notebook(screen)
        screen.keys("e")
        screen.expect(PARENT)
        if vim:
            screen.expect("VIM NORMAL")

        screen.expect_note(edited)
        screen.exit_dactyl()


def run(runner, directory):
    for editor in (reader_notes, detached_notes, project_notebook):
        for vim in (False, True):
            scenario = f"{editor.__name__}_{'vim' if vim else 'standard'}"
            editor(runner, directory / scenario, vim=vim)
            print(f"{scenario} passed", flush=True)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="dactyl-markdown-pty-", dir="/tmp") as temporary:
        directory = Path(temporary)
        run(build_fixture_runner(directory), directory)
