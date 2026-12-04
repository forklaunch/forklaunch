import { SchemaValidator } from "@demo/core";
import { MapToSdk } from '@forklaunch/core/http';
import { notesGet, notesPost, eraseUserData, exportUserData } from "./api/controllers";

//! defines the sdk type for deep linking with types
export type NotesSdk = {
  notes: {
    notesGet: typeof notesGet;
    notesPost: typeof notesPost;
  };
  compliance: {
    eraseUserData: typeof eraseUserData;
    exportUserData: typeof exportUserData;
  };
};

//! creates an instance of the sdkClient
export const notesSdkClient = {
  notes: {
    notesGet: notesGet,
    notesPost: notesPost
  },
  compliance: {
    eraseUserData,
    exportUserData
  }
} satisfies NotesSdk;

//! exports the universally friendly sdk typings
export type NotesSdkClient = MapToSdk<SchemaValidator, NotesSdk>;
