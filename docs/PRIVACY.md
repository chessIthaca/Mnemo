# Privacy

What Mnemo keeps, what it sends, and how you delete it.

## 1. In short

- Mnemo is an app on your computer. Your projects, notes and conversations are stored there.
- There is no Mnemo account and no Mnemo server.
- Mnemo itself does not report how you use it.
- To do its work, Mnemo sends text and code to the AI services **you** set up. Section 3 lists this and everything else that leaves your computer.
- What Mnemo keeps is in a few folders that you can delete yourself. Section 5 names them.

Mnemo also uses parts made by others, such as Microsoft's web view on Windows. This page does not cover what those parts do on their own.

## 2. What Mnemo stores, and where

### In your project: the `.coding` folder

**Shared through Git.** Mnemo commits these to your Git repository by itself, for example when it starts a worker, merges its work or closes a plan:

- plans, reviews and the to-do list (backlog)
- project notes ("knowledge") and the descriptions of what your project should do ("specs")
- if your project has a `.coding/laya` folder: a list of past tasks, with part of each task's text and which model did it

These files can quote your requests and your code. **Once you push, everyone who can read the repository can read them.**

**Kept out of Git.** Mnemo tells Git on your computer to ignore these:

- the conversations of the workers and of Mnemo's own lead, in `.coding/mnemo2/`
- the memory database, which can also hold long outputs of commands and tools, and the index of your code
- logs, in `.coding/logs/`
- pictures you attach to the backlog
- the workers' copies of your project, in the `.worktrees` folder next to `.coding`

**Scratch files.** Task texts for Claude Code agents (`.coding/tmp/`) and screenshots of web pages (`.coding/browser/`) are not committed either. Mnemo tells Git to ignore both folders each time it opens a project. Version 2.17.1 and older did not always do that. If you added all files to Git by hand with one of those versions, check whether these folders are in your repository.

### What is in the logs

- Normally, the log of AI calls holds facts such as time, model and size, but not the text.
- **If a call fails, its full text is saved**, so the problem can be found.
- The full text of every call is saved only if you switch on "Save full prompts and responses to disk" in the Trace tab. It is off by default.
- Mnemo blanks out login data it recognises in these logs. It cannot recognise every secret, for example a password inside your code.
- Messages that pop up in the window are logged too.

### In your user folder: `.mnemo`

The folder is `~/.mnemo` (on Windows: `%USERPROFILE%\.mnemo`). It holds:

- your settings and the list of your projects
- your API keys, unless you chose the system's key store (see below)
- notes that apply to all your projects
- a list of past tasks, with part of each task's text, which helps to pick a model for the next one
- the downloaded search models
- the Claude Code plugin and its helper program
- if you use worker hosts: the data for connecting to them
- a small log for times when no project is open

### Your API keys

- **By default, your keys are plain text in the file `keys.toml`** in that folder. Mnemo sets the file so that only your user account can open it.
- On Windows and Mac you can move them to the system's key store (Windows Credential Manager or macOS Keychain) in **Settings → Safety**. The file then only says which keys exist.
- Logins for MCP servers (extra tools you connect) always stay in `keys.toml`.

### The browser pane

On Windows, the app's window and its browser pane keep their browser data in `%LOCALAPPDATA%\com.mnemo.mnemo2`.

## 3. What leaves your computer

| To whom | What | When and why |
|---|---|---|
| The AI services you set up | Your requests, instructions, project notes, code, pictures, and the results of tools and commands | Whenever the lead or a worker uses a model there. Your API key goes along to log in. If the model runs on your own computer, this stays there. |
| Claude Code, if it leads | The answers of Mnemo's tools: plans, notes, code, worker reports | They become part of your conversation with Claude, which runs through Anthropic. |
| GitHub | A request for the newest version, and the download | Installed releases check 30 seconds after the start and then every 6 hours. An update is installed only when you ask for the restart. Versions you build yourself do not check. |
| Hugging Face, a site for AI models | A request for the search models | Mnemo downloads each model once, by itself, when it first needs it. That can be right after you open your first project. After that, your notes and code are searched on your computer. |
| Websites | The address of the page, and whatever is typed or sent there | When a worker or the lead reads a web page, or when you use the browser pane. |
| MCP servers you add | What the lead or a worker passes to the tool | When such a tool is used. Some of these servers run on your computer, others on the internet. |
| Your Git server, such as GitHub | Your commits, including the shared files from section 2 | When you push or open a pull request, or let an agent do it. |
| Your own worker hosts | Your project's code and history, the workers' tasks and conversations, and project notes | Only if you pair a second computer. Your API keys are not sent to it. |

Two more things to know:

- **Commands can use the internet too.** Workers run commands on your computer, such as installing a package or running your tests. What those send depends on the command.
- **The connection to a worker host is protected against changes, but not encrypted by Mnemo.** Use it in a network you trust, or through a private network such as Tailscale. Until you start pairing a host, Mnemo does not open this connection.

If you add a spec template from a Git address in the settings, Mnemo also downloads it from there.

## 4. What Mnemo reads from Claude Code

This applies only if you use the Mnemo plugin for Claude Code.

**The plugin** talks to the Mnemo app on the same computer. Its own connection goes nowhere else. It sends the app:

- what Claude asks Mnemo's tools to do
- the project folder and the number of the Claude Code session, so messages reach the right one
- when Claude wants to start a helper agent: its type and its task text, so Mnemo can allow it or ask you
- when a helper agent needs a folder: the folder's name and where the conversation file is

The plugin also looks at searches and commands before they run, to suggest a better Mnemo tool. That check happens inside the plugin and is not sent to the app. It also looks in Claude Code's settings files to see whether Mnemo's tools are already allowed. If not, it offers once to set that up.

**Conversation files.** Claude Code keeps its conversations in `~/.claude/projects`. Mnemo reads there to follow helper agents that work for it: are they still busy, how much did they use, what did they report? It also shows their conversation in the app.

- On this computer it opens only the files of helper agents, not your main conversation with Claude.
- To find the right one, it can read the first message of other recent helper agents, also from other projects.
- On a worker host, the worker is a normal Claude Code session. There, Mnemo looks through the first messages of session files to find it.
- Mnemo does not change these files. It saves the agent's final report in your project, in `.coding/mnemo2/`.

## 5. How long it is kept, and how to delete it

Most files stay until you delete them. Some are cleaned up by themselves:

- Mnemo keeps the 5 newest workers whose work is merged, and deletes older ones. You can change the number in the settings, under "Finished sessions kept".
- The logs that hold full texts have a size limit. When it is reached, old entries go.

**One worker.** Deleting a worker in Mnemo removes its conversation, messages, saved screenshots and branch. Plans, reviews, notes, logs and the list of past tasks stay. So does Claude Code's own conversation file. Parts of the deleted worker can remain in a backup and a search file until Mnemo next updates them.

**The lead's conversation.** Starting a new conversation in Mnemo replaces the saved one. One backup copy of the old one stays until Mnemo saves again.

**The logs.** Close Mnemo and delete `.coding/logs/` in your project.

**One project.** Close Mnemo and delete the `.coding` and `.worktrees` folders in your project. Careful: `.worktrees` can hold work that is not merged yet. What was already committed stays in your Git history, and what was pushed stays on the server.

**Everything.**

1. If your keys are in the system's key store, remove your endpoints in Mnemo's settings first. That deletes their keys too.
2. If you use the plugin, remove it with `claude plugin uninstall mnemo@mnemo`.
3. Close Mnemo and uninstall it.
4. Delete the `.mnemo` folder in your user folder.
5. On Windows, delete `%LOCALAPPDATA%\com.mnemo.mnemo2`.
6. Delete the project folders named above, in each project.

This does not delete what others already received, such as your AI service or your Git server. Ask them, or look at their privacy pages.

## 6. Questions

- Questions and mistakes on this page: [open an issue on GitHub](https://github.com/chessIthaca/Mnemo/issues). Issues are public, so leave out private data.
- Security problems: please do not open an issue. [SECURITY.md](../SECURITY.md) says how to report them privately.
- More detail on the files: [CONFIGURATION.md](CONFIGURATION.md). More on second computers: [WORKER-HOSTS.md](WORKER-HOSTS.md).
