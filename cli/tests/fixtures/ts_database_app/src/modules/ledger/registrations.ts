import { MikroORM } from "@mikro-orm/postgresql";
import mikroOrmOptionsConfig from './mikro-orm.config';

const runtimeDependencies = environmentConfig.chain({
  Orm: {
    lifetime: Lifetime.Singleton,
    type: MikroORM,
    factory: () => new MikroORM(mikroOrmOptionsConfig)
  },
});
