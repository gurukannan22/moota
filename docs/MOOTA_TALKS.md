# Moota reacts and talks

At every stage the elephant has its own pose and says one friendly line in a speech bubble.

## Rules

- The heading and the text under it still carry the facts and the instructions. The bubble adds warmth and never holds the only copy of something the person needs.
- Moota speaks as "I", in short plain sentences. It is cheerful and careful, never sarcastic, never panicked, and never blames the person.
- A line must be true. Do not say something is safe, finished or complete unless the engine has said so. "Everything" is only for a clean, finished backup of every kind.
- One Moota and one bubble on a screen.
- Where a stage has several lines, show the first at once, then change every 7 seconds, in order, and go round again. A new stage always starts at its first line.
- The bubble keeps its size while lines change, so nothing on the screen jumps. Reserve room for the longest line of that stage.
- Under Reduce Motion the pose stands still, and the bubble shows the first line only.
- Screen readers hear the first line of each stage once, politely. Later lines are not announced.
- All lines live in `words.ts`, in one typed table with a test that every stage has a pose and at least one line.

## Stages

| Stage | Pose | Lines |
| --- | --- | --- |
| Starting, no answer yet | waiting | Hello! I'm Moota. Let me look for your phone. |
| Google's tool needed | asking | To talk to your phone, I need a small tool from Google. Shall I fetch it? |
| Fetching Google's tool | looking | I'm fetching a small tool from Google, so I can talk to your phone. |
| No phone | waiting | Hello! I'm Moota. Plug in your phone and I'll pack its files. / Got the cable? These steps help your phone say hello to me. |
| Allow needed | asking | Your phone is asking about me. Tap Allow and I can start looking. |
| Phone offline | unplugged | I can almost hear your phone. Could you plug it in again? |
| Several phones | ready | So many phones! Which one shall I pack? |
| Phone just connected | connected | Yay, I found your {model}! / without a model: Yay, I found your phone! |
| Something else went wrong while connecting | oops | Something got in my way. Shall we try again? |
| Looking through files | looking | I'm looking in every folder I can open. / Lots to see here. A full phone can take a few minutes. / I'm only looking. Nothing on your phone changes. |
| Ready | ready | I found {files} files. Shall I pack them up? |
| Ready, nothing found | oops | I looked, but I found no files to pack. |
| Working out what to copy | looking | Let me check what I've packed before. |
| Copying photos | photos | Say cheese! Your photos are coming with me. / I check every file after I copy it. |
| Copying videos | videos | Lights, camera, packing! / Videos are heavy, so this part can take longer. |
| Copying songs | music | I'm humming along while I pack your songs. |
| Copying documents | documents | Glasses on. I'm packing your documents. |
| Copying chats | chats | I'm packing chat photos and voice notes. |
| Copying other files | other | Odds and ends come too. |
| Pausing | keep the current pose | Just finishing what's in my hands. |
| Paused | paused | A little nap. Wake me when you want to carry on. |
| Cable came out | unplugged | Oops, the cable came out. Plug it in and I'll carry on from here. |
| Allow needed again during a backup | asking | Your phone is asking about me again. Tap Allow and I'll carry on. |
| Finished, clean, every kind | done | All packed! I copied and checked every file I found. |
| Finished, some left | ready | Packing is done, but some things stayed behind. Have a look below. |
| Finished, nothing new | done | Nothing new to pack. Your backup is up to date. |
| Did not finish | oops | I didn't get to the end. Start again and I'll skip what I already have. |
| Could not look through the phone | oops | I got stuck while looking through your phone. Shall we try again? |
| Backup stopped by a problem | oops | Something stopped me. Try again and I'll carry on from there. |

"Phone just connected" is shown for 1.6 seconds while the scan is already running. It must not delay the scan. If the scan ends sooner, go straight to the next stage.

If a stage has both "some left" and "nothing new", "some left" wins.

## Errors

The box under the heading shows a plain sentence first. The technical text, such as an exit status, goes under a "Show details" line that opens, with its text selectable so the person can send it. Never drop it.
