import { ClayHost } from "@orkestrate/clay";
import { config, plugin } from "./fixture.js";

const host = await ClayHost.open(config);
try {
  console.log(await host.invoke("title", "issue"));
  await host.install(plugin);
  console.log(await host.invoke("title", "issue"));
  await host.remove(plugin.manifest.name);
  console.log(await host.invoke("title", "issue"));
} finally {
  host.close();
}
