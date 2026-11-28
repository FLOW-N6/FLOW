// Dictionaries per UI area; the key is the English source text from the code.
// Check for missing/surplus entries: `npm run i18n`.

export type Entry = { de: string; fr: string; it: string; es: string };
export type Dict = Record<string, Entry>;

import { backend, core } from "./core";
import { launcher } from "./launcher";
import { analyse } from "./analyse";
import { viewer } from "./viewer";
import { views } from "./views";
import { panels } from "./panels";
import { flow } from "./flow";
import { lists } from "./lists";
import { geo } from "./geo";
import { relations } from "./relations";
import { files } from "./files";
import { imager } from "./imager";
import { unlock } from "./unlock";
import { verify } from "./verify";
import { tools } from "./tools";
import { ffmpeg } from "./ffmpeg";
import { portable } from "./portable";
import { network } from "./network";
import { agent } from "./agent";
import { ai } from "./ai";
import { contrib } from "./contrib";
import { composed, deep, server } from "./server";
import { help } from "./help";
import { backend as report } from "./report";

export const DICT: Dict = { ...backend, ...core, ...launcher, ...analyse, ...viewer, ...views, ...panels, ...flow, ...lists, ...geo, ...relations, ...files, ...imager, ...unlock, ...verify, ...tools, ...ffmpeg, ...portable, ...network, ...agent, ...ai, ...contrib, ...help, ...report, ...server, ...deep, ...composed };
