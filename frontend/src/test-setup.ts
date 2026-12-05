// Every test file's setup. A whole run (or a Docker image build running it alongside
// other builds) can be slow: give findBy*/waitFor 5 seconds rather than 1, so a busy
// machine isn't mistaken for a broken page.
import { configure } from "@testing-library/react";

configure({ asyncUtilTimeout: 5000 });
