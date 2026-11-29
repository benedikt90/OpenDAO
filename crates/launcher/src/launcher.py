"""Native interface, embedded in the launcher binary; state stays with the Rust backend."""
import json
import os
import subprocess
import sys
import threading
import tkinter as tk
from tkinter import ttk, filedialog, messagebox
from tkinter.scrolledtext import ScrolledText

exe = sys.argv[1]
root = tk.Tk()
root.title('OpenDAO Launcher')
root.minsize(640, 650)
root.geometry('760x820')
fields = ['game_dir', 'engine_path', 'campaign', 'load', 'skip_videos', 'extra_args', 'config_file', 'saves_dir', 'area', 'fly', 'no_hud']
values = {key: tk.StringVar(value='0' if key in ('skip_videos', 'fly', 'no_hud') else '') for key in fields}
features = []
feature_values = {}
feature_controls = {}
status = tk.StringVar(value='Ready.')
player = None

def encode():
    return ''.join(v.get().encode('utf-8').hex() + '\n' for v in
                   ([values[k] for k in fields] + [feature_values[f['name']] for f in features]))

def backend(action, data=None):
    return subprocess.run([exe, action], input=data, text=True, capture_output=True, encoding='utf-8')

def load_features():
    result = backend('--ui-features')
    if result.returncode:
        raise ValueError(result.stdout.strip() or 'Could not load engine options.')
    return json.loads(result.stdout)

def show_error(text):
    status.set(text)
    messagebox.showerror('OpenDAO Launcher', text, parent=root)

def show_launch_failure(text):
    summary, _, details = text.partition('\n')
    if not details.strip():
        show_error(summary)
        return
    status.set(summary)
    dialog = tk.Toplevel(root)
    dialog.title('Could not run OpenDAO')
    dialog.transient(root)
    frame = ttk.Frame(dialog, padding=12)
    frame.pack(fill='both', expand=True)
    ttk.Label(frame, text=summary, wraplength=520).pack(anchor='w', pady=(0, 8))
    log = ScrolledText(frame, width=68, height=12, wrap='word')
    log.insert('1.0', details)
    log.configure(state='disabled')
    log.pack(fill='both', expand=True)
    log.see('end')
    actions = ttk.Frame(frame)
    actions.pack(fill='x', pady=(8, 0))
    def copy_details():
        root.clipboard_clear()
        root.clipboard_append(text)
    ttk.Button(actions, text='Copy details', command=copy_details).pack(side='left')
    close = ttk.Button(actions, text='Close', command=dialog.destroy)
    close.pack(side='right')
    dialog.bind('<Escape>', lambda _event: dialog.destroy())
    close.focus_set()

def save():
    try:
        result = backend('--ui-save', encode())
        if result.returncode: show_error(result.stdout.strip() or 'Could not save settings.')
        else: status.set(result.stdout.strip())
    except (OSError, ValueError) as e: show_error(str(e))

def launch():
    global player
    if player is not None and player.poll() is None:
        status.set('The player is already running.')
        return
    try:
        player = subprocess.Popen([exe, '--ui-launch'], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding='utf-8')
        player.stdin.write(encode())
        player.stdin.close()
        launch_button.configure(state='disabled')
        status.set('Starting player…')
        p = player
        def wait():
            # The first line announces startup; the second reports the exit.
            first = p.stdout.readline().strip()
            if first:
                root.after(0, lambda: status.set(first))
            rest = p.stdout.read().strip()
            code = p.wait()
            def done():
                launch_button.configure(state='normal')
                if code: show_launch_failure(rest or first or 'Could not start player.')
                else: status.set(rest or first or 'Player exited.')
            try: root.after(0, done)
            except RuntimeError: pass
        threading.Thread(target=wait, daemon=True).start()
    except (OSError, ValueError) as e:
        launch_button.configure(state='normal')
        show_error(str(e))

def browse(key, directory):
    selected = filedialog.askdirectory(parent=root) if directory else filedialog.askopenfilename(parent=root)
    if selected: values[key].set(selected)

def field(parent, key, label, hint, directory=None):
    group = ttk.Frame(parent)
    group.pack(fill='x', pady=(0, 8))
    ttk.Label(group, text=label).pack(anchor='w')
    line = ttk.Frame(group)
    line.pack(fill='x', pady=(2, 0))
    ttk.Entry(line, textvariable=values[key]).pack(side='left', fill='x', expand=True)
    if directory is not None:
        ttk.Button(line, text='Browse…', command=lambda: browse(key, directory)).pack(side='left', padx=(6,0))
    ttk.Label(group, text=hint, foreground='#666666', wraplength=690).pack(anchor='w')

def checkbox(parent, key, text):
    ttk.Checkbutton(parent, text=text, variable=values[key], onvalue='1', offvalue='0').pack(anchor='w', pady=(0,4))

container = ttk.Frame(root, padding=16)
container.pack(fill='both', expand=True)
ttk.Label(container, text='OpenDAO', font=('Helvetica', 22, 'bold')).pack(anchor='w')
ttk.Label(container, text='Set up Dragon Age: Origins and start the player.').pack(anchor='w', pady=(0,10))
tabs = ttk.Notebook(container)
tabs.pack(fill='both', expand=True)
general = ttk.Frame(tabs, padding=12)
advanced = ttk.Frame(tabs, padding=12)
tabs.add(general, text='Game')
tabs.add(advanced, text='More options')
engine_options = ttk.Frame(tabs, padding=12)
tabs.add(engine_options, text='Engine options')
field(general, 'game_dir', 'Game folder', 'Installed game folder. Leave blank to use DAO_PATH.', True)
field(general, 'engine_path', 'Player executable', 'Optional. Defaults to origins-engine beside the launcher.', False)
field(general, 'saves_dir', 'Save folder', 'Optional. Leave blank to use the player’s default save location.', True)
checkbox(general, 'skip_videos', 'Skip intro and other videos')
field(advanced, 'campaign', 'Campaign', 'Campaign index or UID. Leave blank for Single Player.')
field(advanced, 'load', 'Load save', 'Save slot such as Slot_5. Leave blank for the main menu.')
field(advanced, 'area', 'Start in an area', 'Area resource name; starts a playable hero. Cannot be combined with Load save.')
checkbox(advanced, 'fly', 'Free camera (main menu or loaded save)')
checkbox(advanced, 'no_hud', 'Hide HUD (requires an area)')
field(advanced, 'config_file', 'Player configuration', 'Optional file containing graphics and audio settings.', False)
field(advanced, 'extra_args', 'Additional player arguments', 'Advanced: quote values containing spaces. See origins-engine --help.')
# Engine options are supplied by the same registry that validates and launches them.
# A section selector makes long lists navigable while the scrollbar reaches every row.
try:
    features = load_features()
    for feature in features:
        feature_values[feature['name']] = tk.StringVar(value='')
    sections = list(dict.fromkeys(f['section'] for f in features))
    navigation = ttk.Frame(engine_options)
    navigation.pack(fill='x', pady=(0, 8))
    ttk.Label(navigation, text='Go to section:').pack(side='left', padx=(0, 6))
    section_choice = ttk.Combobox(navigation, values=sections, state='readonly')
    section_choice.pack(side='left', fill='x', expand=True)
    if sections: section_choice.current(0)
    search_line = ttk.Frame(engine_options)
    search_line.pack(fill='x', pady=(0, 8))
    ttk.Label(search_line, text='Find an option:').pack(side='left', padx=(0, 6))
    search_text = tk.StringVar()
    ttk.Entry(search_line, textvariable=search_text).pack(side='left', fill='x', expand=True)
    scroll_area = ttk.Frame(engine_options)
    scroll_area.pack(fill='both', expand=True)
    canvas = tk.Canvas(scroll_area, highlightthickness=0, borderwidth=0)
    scrollbar = ttk.Scrollbar(scroll_area, orient='vertical', command=canvas.yview)
    canvas.configure(yscrollcommand=scrollbar.set)
    scrollbar.pack(side='right', fill='y')
    canvas.pack(side='left', fill='both', expand=True)
    options_body = ttk.Frame(canvas)
    body_window = canvas.create_window((0, 0), window=options_body, anchor='nw')
    options_body.bind('<Configure>', lambda event: canvas.configure(scrollregion=canvas.bbox('all')))
    canvas.bind('<Configure>', lambda event: canvas.itemconfigure(body_window, width=event.width))
    section_frames = {}
    feature_rows = {}
    for section in sections:
        group = ttk.LabelFrame(options_body, text=section, padding=10)
        group.pack(fill='x', pady=(0, 10))
        section_frames[section] = group
        for feature in (f for f in features if f['section'] == section):
            row = ttk.Frame(group)
            row.pack(fill='x', pady=(0, 10))
            feature_rows[feature['name']] = row
            ttk.Label(row, text=feature['label']).pack(anchor='w')
            ttk.Label(row, text=feature['description'], foreground='#666666',
                      wraplength=570, justify='left').pack(anchor='w', pady=(1, 3))
            variable = feature_values[feature['name']]
            choices = feature.get('choices', [])
            if choices:
                # Keep the persisted value separate from the human-readable choice.
                labels = [choice['label'] for choice in choices]
                choice_values = [choice['value'] for choice in choices]
                display = tk.StringVar()
                def update_display(*_, variable=variable, display=display,
                                   labels=labels, choice_values=choice_values):
                    value = variable.get()
                    display.set(labels[choice_values.index(value)] if value in choice_values else value)
                variable.trace_add('write', update_display)
                update_display()
                control = ttk.Combobox(row, textvariable=display, values=labels, state='readonly')
                def selected(event, variable=variable, control=control, choice_values=choice_values):
                    index = control.current()
                    if index >= 0: variable.set(choice_values[index])
                control.bind('<<ComboboxSelected>>', selected)
            else:
                control = ttk.Entry(row, textvariable=variable)
            control.pack(fill='x')
            feature_controls[feature['name']] = control
    def filter_options(*_):
        query = search_text.get().strip().casefold()
        selected_section = section_choice.get()
        for section, group in section_frames.items():
            group.pack_forget()
            matches = []
            for feature in (f for f in features if f['section'] == section):
                row = feature_rows[feature['name']]
                row.pack_forget()
                haystack = ' '.join(str(feature[k]) for k in ('name', 'label', 'description', 'section')).casefold()
                if (query and query in haystack) or (not query and section == selected_section):
                    matches.append(row)
            if matches:
                group.pack(fill='x', pady=(0, 10))
                for row in matches: row.pack(fill='x', pady=(0, 10))
        canvas.yview_moveto(0)
    def go_to_section(event):
        search_text.set('')
        filter_options()
    section_choice.bind('<<ComboboxSelected>>', go_to_section)
    search_text.trace_add('write', filter_options)
    filter_options()
    def mouse_wheel(event):
        widget = root.winfo_containing(event.x_root, event.y_root)
        while widget is not None and widget != engine_options:
            widget = widget.master
        if widget is None: return
        if event.num == 4: amount = -1
        elif event.num == 5: amount = 1
        else: amount = -1 if event.delta > 0 else 1
        canvas.yview_scroll(amount, 'units')
        return 'break'
    root.bind_all('<MouseWheel>', mouse_wheel, add='+')
    root.bind_all('<Button-4>', mouse_wheel, add='+')
    root.bind_all('<Button-5>', mouse_wheel, add='+')
except (OSError, ValueError, KeyError, TypeError) as e:
    feature_error = 'Could not load engine options: ' + str(e)
    ttk.Label(engine_options, text=feature_error, wraplength=570).pack(anchor='w')
    root.after(0, lambda: show_error(feature_error))

actions = ttk.Frame(container)
actions.pack(fill='x', pady=(12,0))
launch_button = ttk.Button(actions, text='Launch game', command=launch)
launch_button.pack(side='left')
save_button = ttk.Button(actions, text='Save settings', command=save)
save_button.pack(side='left', padx=8)
if not features:
    launch_button.configure(state='disabled')
    save_button.configure(state='disabled')
ttk.Button(actions, text='Close launcher', command=root.destroy).pack(side='right')
ttk.Label(container, textvariable=status, wraplength=700).pack(anchor='w', pady=(10,0))
try:
    result = backend('--ui-load')
    if result.returncode: root.after(0, lambda: show_error(result.stdout.strip()))
    else:
        lines = result.stdout.splitlines()
        if len(lines) != len(fields) + len(features): raise ValueError('Invalid settings response')
        for variable, line in zip([values[k] for k in fields] +
                                  [feature_values[f['name']] for f in features], lines):
            variable.set(bytes.fromhex(line).decode('utf-8'))
except (OSError, ValueError, UnicodeError) as e:
    error_text = 'Could not load settings: ' + str(e)
    root.after(0, lambda: show_error(error_text))
root.mainloop()
