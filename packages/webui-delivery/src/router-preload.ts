// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

// Keep this entry independent of the router barrel. A static import of the
// same module that an app later imports dynamically can pull it into startup.
export { routePreload, type RoutePreload } from './preload.js';
