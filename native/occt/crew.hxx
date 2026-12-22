// Work shared out over the machine's cores.
//
// OpenCASCADE has OSD_Parallel for this, but whole solids are healed here,
// which goes far deeper than the loops that is made for: its own threads
// have half a megabyte of stack on a Mac.

#ifndef TEQUILA_OCCT_CREW_HXX
#define TEQUILA_OCCT_CREW_HXX

#include <algorithm>
#include <atomic>
#include <cstddef>
#include <exception>
#include <functional>
#include <mutex>
#include <thread>
#include <vector>
#ifndef _WIN32
#include <pthread.h>
#endif

namespace crew {

inline size_t cores() { return std::max<size_t>(1, std::thread::hardware_concurrency()); }

class Job
{
public:
  Job(size_t count, const std::function<void(size_t)>& work) : myCount(count), myWork(work) {}

  // Takes the next piece until there is none left. The first failure ends
  // the job, and is raised again by whoever asked for it.
  void take_part()
  {
    try
    {
      for (size_t i = myNext++; i < myCount; i = myNext++)
      {
        myWork(i);
      }
    }
    catch (...)
    {
      std::lock_guard<std::mutex> lock(myMutex);
      if (!myFailure)
      {
        myFailure = std::current_exception();
      }
      myNext = myCount;
    }
  }

  void finish()
  {
    if (myFailure)
    {
      std::rethrow_exception(myFailure);
    }
  }

private:
  const size_t                       myCount;
  const std::function<void(size_t)>& myWork;
  std::atomic<size_t>                myNext{0};
  std::mutex                         myMutex;
  std::exception_ptr                 myFailure;
};

// Calls work(0) to work(count - 1), in that order but side by side, and
// comes back when all are done. No more threads than one for every `least`
// pieces: a few small ones are not worth waking a thread for.
inline void share(size_t count, const std::function<void(size_t)>& work, size_t least = 1)
{
  Job          job(count, work);
  const size_t workers = std::min(cores(), (count + least - 1) / least);
#ifdef _WIN32
  // As much stack as the program's own thread, which healed everything before.
  std::vector<std::thread> threads;
  for (size_t i = 1; i < workers; ++i)
  {
    try
    {
      threads.emplace_back([&job] { job.take_part(); });
    }
    catch (const std::exception&)
    {
      break;
    }
  }
  job.take_part();
  for (std::thread& thread : threads)
  {
    thread.join();
  }
#else
  std::vector<pthread_t> threads;
  pthread_attr_t         roomy;
  pthread_attr_init(&roomy);
  pthread_attr_setstacksize(&roomy, 16 * 1024 * 1024);
  for (size_t i = 1; i < workers; ++i)
  {
    pthread_t  thread;
    const auto entry = [](void* job) -> void* {
      static_cast<Job*>(job)->take_part();
      return nullptr;
    };
    if (pthread_create(&thread, &roomy, entry, &job) != 0)
    {
      break;
    }
    threads.push_back(thread);
  }
  pthread_attr_destroy(&roomy);
  job.take_part();
  for (const pthread_t& thread : threads)
  {
    pthread_join(thread, nullptr);
  }
#endif
  job.finish();
}

} // namespace crew

#endif
